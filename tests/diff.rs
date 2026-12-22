//! Unified diffs applied strictly (src/diff.rs): each hunk where its header says, its context and removed lines exactly
//! as the file has them, no fuzz and no offset; and what is refused.

use x10_ikvm_fix::diff::{Diff, Line};

const FILE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";

/// Two hunks, as `diff -U1` writes them: a line replaced, then two put in after "five".
const DIFF: &str = "--- a/dir/file.js\n+++ b/dir/file.js\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n@@ -5,2 +5,4 @@\n five\n+five and a half\n+five and three quarters\n six\n";

#[test]
fn a_diff_reads_as_diff_writes_it_and_applies_where_its_header_says() {
    let diff = Diff::parse(DIFF).unwrap();
    assert_eq!(diff.path, "dir/file.js");
    assert_eq!(diff.hunks.len(), 2);
    assert_eq!(
        diff.hunks[0].lines,
        [
            Line::Context("one".into()),
            Line::Removed("two".into()),
            Line::Added("TWO".into()),
            Line::Context("three".into())
        ]
    );
    assert_eq!(
        diff.apply(FILE).unwrap(),
        "one\nTWO\nthree\nfour\nfive\nfive and a half\nfive and three quarters\nsix\nseven\n"
    );
    assert_eq!(diff.added(), "TWO\nfive and a half\nfive and three quarters\n");
    assert_eq!(diff.carried(), "one\ntwo\nthree\nfive\nsix\n");
}

#[test]
fn a_diff_reversed_takes_its_result_back_to_the_file_and_nothing_else() {
    let diff = Diff::parse(DIFF).unwrap();
    let back = diff.reversed();
    assert_eq!(back.apply(&diff.apply(FILE).unwrap()).unwrap(), FILE);
    assert_eq!((back.added(), back.reversed()), ("two\n".to_string(), diff));
    let error = format!("{:#}", back.apply(FILE).unwrap_err());
    assert!(error.contains("line 2 isn't what the hunk -1,3 +1,3 has there"), "{error}");
}

#[test]
fn a_file_other_than_the_one_the_diff_was_made_against_is_refused() {
    let diff = Diff::parse(DIFF).unwrap();
    let error = format!("{:#}", diff.apply(&FILE.replace("two", "2")).unwrap_err());
    assert_eq!(
        error,
        "dir/file.js: line 2 isn't what the hunk -1,3 +1,3 has there: this isn't the file the diff was made against"
    );
    // The same lines a line further down: no offset is looked for.
    let error = format!("{:#}", diff.apply(&format!("zero\n{FILE}")).unwrap_err());
    assert!(error.contains("line 1 isn't what the hunk -1,3 +1,3 has there"), "{error}");
    assert!(diff.apply("one\ntwo\nthree\n").unwrap_err().to_string().contains("runs past the file's end"));
    assert!(diff.apply("one\ntwo").is_err(), "a file without a newline at its end");
}

#[test]
fn a_hunk_whose_header_puts_it_elsewhere_in_the_result_is_refused() {
    let shifted = DIFF.replace("@@ -5,2 +5,4 @@", "@@ -5,2 +6,4 @@");
    let error = format!("{:#}", Diff::parse(&shifted).unwrap().apply(FILE).unwrap_err());
    assert_eq!(error, "dir/file.js: the hunk -5,2 +6,4 would start at line 5 of the result, not where its header says");
}

#[test]
fn what_isnt_a_diff_of_one_file_is_refused() {
    let error = |text: &str| format!("{:#}", Diff::parse(text).unwrap_err());
    assert_eq!(
        error(&DIFF.replace("+++ b/dir/file.js", "+++ b/dir/other.js")),
        "the diff is of a/dir/file.js against b/dir/other.js, not of one file"
    );
    assert_eq!(
        error(&DIFF.replace("@@ -1,3 +1,3 @@", "@@ -1,4 +1,3 @@")),
        "the hunk -1,4 +1,3 has a line that is neither context, removed nor added"
    );
    assert_eq!(
        error(&DIFF.replace("@@ -5,2 +5,4 @@", "@@ -5,1 +5,4 @@")),
        "the hunk -5,1 +5,4 has more lines than its counts"
    );
    assert_eq!(
        error(&format!("{DIFF}\\ No newline at end of file\n")),
        "the diff has a file without a newline at its end, which isn't handled here"
    );
    assert_eq!(error("--- a/x\n+++ b/x\n"), "the diff of x has no hunk");
    assert_eq!(error(DIFF.trim_end()), "the diff doesn't end with a newline");
    assert!(error("not a diff\n").contains("isn't its --- line"));
    // Hunks out of order.
    let swapped = "--- a/f\n+++ b/f\n@@ -5,1 +5,1 @@\n five\n@@ -1,1 +1,1 @@\n one\n";
    assert_eq!(error(swapped), "the hunk -1,1 +1,1 starts before the end of the one before it");
}

#[test]
fn an_empty_line_of_context_may_have_lost_its_space() {
    let file = "a\n\nb\n";
    let diff = Diff::parse("--- a/f\n+++ b/f\n@@ -1,3 +1,4 @@\n a\n\n+between\n b\n").unwrap();
    assert_eq!(diff.apply(file).unwrap(), "a\n\nbetween\nb\n");
}

#[test]
fn a_diff_that_only_inserts_at_the_top_applies() {
    let diff = Diff::parse("--- a/f\n+++ b/f\n@@ -0,0 +1,1 @@\n+first\n").unwrap();
    assert_eq!(diff.apply("second\n").unwrap(), "first\nsecond\n");
}
