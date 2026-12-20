//! What the BMC serves, saved to a directory under the paths it serves it at, against the image's own files: a script or
//! stylesheet, `novnc/include/keyboard.js`, is the web filesystem's file at the same path, byte for byte; a page,
//! `man_ikvm_html5_bootstrap.html`, saved from `/cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap`, is the
//! template `/page/man_ikvm_html5_bootstrap.www`, which the CGI serves with each `$(TAG)` filled in (the iKVM page's
//! `$(SID)` with the session's own value, never said) and the page's CSRF script, `<script>SmcCsrfInsert (...)</script>`,
//! put before `</body>`.

use anyhow::Result;

use crate::cramfs::Cramfs;

/// How a file served compares with the image's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The same bytes as the image's file.
    Same,
    /// The image's page, with this many tags filled in, the CSRF script the CGI adds aside.
    Filled(usize),
    Differs,
    /// No file of the web filesystem: a CGI's answer, saved beside them.
    NotInImage,
}

/// A file served, compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compared {
    /// Its path in the directory given.
    pub served: String,
    /// The web filesystem's file it was compared with.
    pub image: Option<String>,
    pub verdict: Verdict,
}

impl Compared {
    pub fn said(&self) -> String {
        let image = self.image.as_deref().unwrap_or_default();
        match &self.verdict {
            Verdict::Same => format!("ok {} is the image's {image}, byte for byte", self.served),
            Verdict::Filled(tags) => format!(
                "ok {} is the image's {image}, its {tags} tag(s) filled in by the CGI, its CSRF script aside",
                self.served
            ),
            Verdict::Differs => format!("NOT OK {} isn't the image's {image}", self.served),
            Verdict::NotInImage => {
                format!("note: {} is no file of the image's web filesystem (a CGI's answer)", self.served)
            }
        }
    }
}

/// `page` without the CSRF script the CGI puts in.
fn without_csrf(page: &str) -> String {
    let mut page = page.to_string();
    while let Some(start) = page.find("<script>SmcCsrfInsert (") {
        let Some(end) = page[start..].find("</script>") else {
            break;
        };
        page.replace_range(start..start + end + "</script>".len(), "");
    }
    page
}

/// Whether `served` is `template` with each `$(TAG)` in it filled in with text of one line, and how many tags it has.
pub fn fills(template: &str, served: &str) -> Option<usize> {
    let served = without_csrf(served);
    let mut literals = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("$(") {
        let end = rest[start..].find(')')? + start;
        literals.push(&rest[..start]);
        rest = &rest[end + 1..];
    }
    literals.push(rest);
    let tags = literals.len() - 1;
    let mut at = served.strip_prefix(literals[0])?;
    for literal in &literals[1..] {
        let found = if literal.is_empty() { at.find('\n').unwrap_or(at.len()) } else { at.find(literal)? };
        if at[..found].contains('\n') {
            return None;
        }
        at = &at[found + literal.len()..];
    }
    at.is_empty().then_some(tags)
}

/// Each file `served`, by its path in the directory given, compared with `web`'s.
pub fn compare(web: &Cramfs, served: &[(String, Vec<u8>)]) -> Result<Vec<Compared>> {
    let mut compared = Vec::new();
    for (path, bytes) in served {
        let direct = format!("/{path}");
        let page =
            path.strip_suffix(".html").filter(|stem| !stem.contains('/')).map(|stem| format!("/page/{stem}.www"));
        let (image, verdict) = if web.find(&direct).is_ok() {
            let verdict = if web.read(&direct)? == *bytes { Verdict::Same } else { Verdict::Differs };
            (Some(direct), verdict)
        } else if let Some(page) = page.filter(|page| web.find(page).is_ok()) {
            let template = web.read(&page)?;
            let verdict = match (std::str::from_utf8(&template), std::str::from_utf8(bytes)) {
                (Ok(template), Ok(served)) => fills(template, served).map_or(Verdict::Differs, Verdict::Filled),
                _ => Verdict::Differs,
            };
            (Some(page), verdict)
        } else {
            (None, Verdict::NotInImage)
        };
        compared.push(Compared { served: path.clone(), image, verdict });
    }
    Ok(compared)
}
