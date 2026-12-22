//! Unified diffs, as `diff -U1` writes them (the files under patches/), applied strictly: each hunk exactly where its
//! header puts it, every line of context and every line removed exactly as the file has it there; no fuzz, no offset.
//! The patch around it then checks the result's SHA-256 ([`crate::patch::Patch::apply`]), so a diff applies to the one
//! file it was made against, and gives the one result it was made to give, or nothing.
//!
//! The diffs are the whole of this project's change to the vendor's files: our own lines, and around them only the
//! lines of context that say where they go.

use anyhow::{Context, Result, anyhow, bail, ensure};

/// A line of a hunk, without its newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// In the file and in the result alike.
    Context(String),
    /// In the file alone.
    Removed(String),
    /// In the result alone.
    Added(String),
}

/// A hunk: where it starts in the file and in the result, as its header says them, and its lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<Line>,
}

impl Hunk {
    /// The 0-based index of its first line in the file, or of the line it goes before if it has none there: a count of
    /// 0 puts the start at the line before.
    fn old_first(&self) -> Result<usize> {
        first(self.old_start, self.old_count)
    }

    fn new_first(&self) -> Result<usize> {
        first(self.new_start, self.new_count)
    }
}

fn first(start: usize, count: usize) -> Result<usize> {
    if count == 0 { Ok(start) } else { start.checked_sub(1).ok_or_else(|| anyhow!("a hunk starts at line 0")) }
}

/// A diff of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// The file's path, from its `--- a/PATH` and `+++ b/PATH`, without the `a/` and `b/`.
    pub path: String,
    pub hunks: Vec<Hunk>,
}

/// A hunk header's `START[,COUNT]`; a count left out is 1.
fn range(text: &str) -> Result<(usize, usize)> {
    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
    let number = |text: &str| text.parse::<usize>().with_context(|| format!("{text:?} isn't a line number or count"));
    Ok((number(start)?, number(count)?))
}

/// A hunk's header, `@@ -OLD +NEW @@`, anything after its closing `@@` aside.
fn header(line: &str) -> Result<((usize, usize), (usize, usize))> {
    let rest = line.strip_prefix("@@ -").ok_or_else(|| anyhow!("{line:?} isn't a hunk's header"))?;
    let (ranges, _) = rest.split_once(" @@").ok_or_else(|| anyhow!("{line:?} isn't a hunk's header"))?;
    let (old, new) = ranges.split_once(" +").ok_or_else(|| anyhow!("{line:?} isn't a hunk's header"))?;
    Ok((range(old)?, range(new)?))
}

/// A file's path from its line `--- a/PATH` or `+++ b/PATH`, a timestamp after a tab aside.
fn path<'t>(line: Option<&'t str>, marker: &str, side: &str) -> Result<&'t str> {
    let said = marker.trim_end();
    let line = line.ok_or_else(|| anyhow!("the diff has no {said} line"))?;
    let rest = line.strip_prefix(marker).ok_or_else(|| anyhow!("the diff's line {line:?} isn't its {said} line"))?;
    let rest = rest.split('\t').next().unwrap_or_default();
    rest.strip_prefix(side).ok_or_else(|| anyhow!("the diff's {said} names {rest:?}, not {side}PATH"))
}

impl Diff {
    /// `text`, a unified diff of one file. An error for anything else, a hunk whose lines don't add up to its counts, a
    /// hunk out of order, or a file without a newline at its end (`\ No newline at end of file`).
    pub fn parse(text: &str) -> Result<Diff> {
        let body = text.strip_suffix('\n').ok_or_else(|| anyhow!("the diff doesn't end with a newline"))?;
        let mut lines = body.split('\n').peekable();
        let old = path(lines.next(), "--- ", "a/")?;
        let new = path(lines.next(), "+++ ", "b/")?;
        ensure!(old == new, "the diff is of a/{old} against b/{new}, not of one file");
        let mut hunks: Vec<Hunk> = Vec::new();
        while let Some(line) = lines.next() {
            let ((old_start, old_count), (new_start, new_count)) = header(line)?;
            let mut hunk = Hunk { old_start, old_count, new_start, new_count, lines: Vec::new() };
            let (mut olds, mut news) = (0, 0);
            while olds < old_count || news < new_count {
                let line = lines.next().ok_or_else(|| anyhow!("the hunk {line:?} ends before its counts"))?;
                // An empty line is an empty line of context whose space was taken away, as some editors do.
                let kind = line.as_bytes().first().copied().unwrap_or(b' ');
                let text = line.get(1..).unwrap_or_default();
                match kind {
                    b' ' => {
                        hunk.lines.push(Line::Context(text.to_string()));
                        (olds, news) = (olds + 1, news + 1);
                    }
                    b'-' => {
                        hunk.lines.push(Line::Removed(text.to_string()));
                        olds += 1;
                    }
                    b'+' => {
                        hunk.lines.push(Line::Added(text.to_string()));
                        news += 1;
                    }
                    b'\\' => bail!("the diff has a file without a newline at its end, which isn't handled here"),
                    _ => bail!("the hunk {} has a line that is neither context, removed nor added", hunk_said(&hunk)),
                }
            }
            ensure!(
                olds == old_count && news == new_count,
                "the hunk {} has more lines than its counts",
                hunk_said(&hunk)
            );
            if let Some(last) = hunks.last() {
                ensure!(
                    hunk.old_first()? >= last.old_first()? + last.old_count,
                    "the hunk {} starts before the end of the one before it",
                    hunk_said(&hunk)
                );
            }
            if lines.peek().is_some_and(|next| next.starts_with('\\')) {
                bail!("the diff has a file without a newline at its end, which isn't handled here");
            }
            hunks.push(hunk);
        }
        ensure!(!hunks.is_empty(), "the diff of {old} has no hunk");
        Ok(Diff { path: old.to_string(), hunks })
    }

    /// `file` with the diff applied: each hunk where its header says, in the file and in the result, its context and
    /// removed lines exactly as the file has them there. An error, naming the first line that isn't so, otherwise.
    pub fn apply(&self, file: &str) -> Result<String> {
        ensure!(file.ends_with('\n'), "{} doesn't end with a newline", self.path);
        let lines: Vec<&str> = file.split_inclusive('\n').map(|line| line.strip_suffix('\n').unwrap_or(line)).collect();
        let mut out: Vec<&str> = Vec::with_capacity(lines.len());
        let mut at = 0;
        for hunk in &self.hunks {
            let first = hunk.old_first()?;
            ensure!(
                first + hunk.old_count <= lines.len(),
                "{}: the hunk {} runs past the file's end, line {}",
                self.path,
                hunk_said(hunk),
                lines.len()
            );
            out.extend_from_slice(&lines[at..first]);
            ensure!(
                out.len() == hunk.new_first()?,
                "{}: the hunk {} would start at line {} of the result, not where its header says",
                self.path,
                hunk_said(hunk),
                out.len() + 1
            );
            let mut old = first;
            for line in &hunk.lines {
                match line {
                    Line::Context(text) | Line::Removed(text) => {
                        ensure!(
                            lines[old] == text,
                            "{}: line {} isn't what the hunk {} has there: this isn't the file the diff was made against",
                            self.path,
                            old + 1,
                            hunk_said(hunk)
                        );
                        if matches!(line, Line::Context(_)) {
                            out.push(text);
                        }
                        old += 1;
                    }
                    Line::Added(text) => out.push(text),
                }
            }
            at = old;
        }
        out.extend_from_slice(&lines[at..]);
        let mut result = out.join("\n");
        result.push('\n');
        Ok(result)
    }

    /// The diff that undoes this one: what it added removed, what it removed added, and each hunk where this one left it.
    pub fn reversed(&self) -> Diff {
        let hunks = self
            .hunks
            .iter()
            .map(|hunk| Hunk {
                old_start: hunk.new_start,
                old_count: hunk.new_count,
                new_start: hunk.old_start,
                new_count: hunk.old_count,
                lines: hunk
                    .lines
                    .iter()
                    .map(|line| match line {
                        Line::Context(text) => Line::Context(text.clone()),
                        Line::Removed(text) => Line::Added(text.clone()),
                        Line::Added(text) => Line::Removed(text.clone()),
                    })
                    .collect(),
            })
            .collect();
        Diff { path: self.path.clone(), hunks }
    }

    /// Every line the diff adds, in order, each with its newline: our own text, as a reader of the patch sees it.
    pub fn added(&self) -> String {
        self.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter_map(|line| match line {
                Line::Added(text) => Some(format!("{text}\n")),
                _ => None,
            })
            .collect()
    }

    /// Every line the diff keeps or removes, its context and removed lines, in order, each with its newline: the
    /// file's own text that the diff carries.
    pub fn carried(&self) -> String {
        self.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter_map(|line| match line {
                Line::Context(text) | Line::Removed(text) => Some(format!("{text}\n")),
                Line::Added(_) => None,
            })
            .collect()
    }
}

/// A hunk as its header names it: `-231,5 +231,7`.
fn hunk_said(hunk: &Hunk) -> String {
    format!("-{},{} +{},{}", hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count)
}
