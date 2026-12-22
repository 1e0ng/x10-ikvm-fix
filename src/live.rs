//! The patch applied to what a running BMC serves, by a proxy in front of it (`x10-ikvm-fix preview`), to try the
//! patched console in your own browser before anything is flashed. What it serves in place of the BMC's files is made
//! from your own copy of Supermicro's image, as `build` makes it ([`prepare`]):
//!
//! - **A script** the patch changes ([`script`]) is served as the patch makes it, whole, but only in place of the BMC's
//!   own whose SHA-256 is 3.90's, the original the patch is for, or an earlier version's of this tool, which the BMC may
//!   have been flashed with ([`Patch::earlier`]); any other passes through as the BMC served it.
//! - **The iKVM page** ([`page`]) can't be served whole: the BMC serves it as its template with the CGI's tags filled
//!   in, the session's own `$(SID)` among them, and its CSRF script added (served.rs). So it is patched as it passes:
//!   only where it is 3.90's template, from the image, with its tags filled in, or an earlier version's, whose own diff
//!   is undone in it first; the diff applied to it as served, every line of context where the template has it; and only
//!   if it then is the patch's template filled in the same.
//!
//! A request asks for one of them ([`requested`]) by the path the BMC serves it at: a script by its own,
//! `/novnc/include/keyboard.js`; a page, `/page/<name>.www`, by `/cgi/url_redirect.cgi?url_name=<name>`.

use anyhow::{Context, Result, bail, ensure};

use crate::diff::Diff;
use crate::image::Image;
use crate::patch::{Firmware, Patch};
use crate::{served, sha256};

/// What the preview serves for a file the patch changes.
#[derive(Debug, Clone)]
pub enum Kind {
    /// A script, whole, as the patch makes it.
    Script { patched: Vec<u8> },
    /// A page: the image's template, 3.90's, and the patch's, and our earlier versions', each made from it.
    Page { template: String, patched: String, earlier: Vec<EarlierPage> },
}

/// A page's template as an earlier version of this tool made it.
#[derive(Debug, Clone)]
pub struct EarlierPage {
    pub version: &'static str,
    pub template: String,
    /// The diff that gives 3.90's back.
    pub undo: Diff,
}

/// A file the patch changes, ready to be served in place of the BMC's.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub patch: Patch,
    pub kind: Kind,
}

/// Whether `path` is a page, a template the CGI fills in, rather than a file served as it is.
pub fn is_page(path: &str) -> bool {
    path.ends_with(".www")
}

/// Each file `firmware`'s patch changes, made from `image`'s own, as `build` makes it: an error unless each is 3.90's
/// and comes out as the patch's, by their SHA-256.
pub fn prepare(image: &Image, firmware: &Firmware) -> Result<Vec<Prepared>> {
    let mut prepared = Vec::new();
    for patch in firmware.patches {
        let original = image.web.read(patch.path)?;
        let patched = patch.apply(&original)?;
        let kind = if is_page(patch.path) {
            let text = |bytes| String::from_utf8(bytes).with_context(|| format!("{} isn't text", patch.path));
            let mut earlier = Vec::new();
            for one in patch.earlier {
                let (template, diff) = patch.apply_earlier(one, &original)?;
                earlier.push(EarlierPage { version: one.version, template: text(template)?, undo: diff.reversed() });
            }
            Kind::Page { template: text(original)?, patched: text(patched)?, earlier }
        } else {
            Kind::Script { patched }
        };
        prepared.push(Prepared { patch: *patch, kind });
    }
    Ok(prepared)
}

/// The CGI the BMC's pages are opened through, by their `url_name`.
pub const REDIRECT: &str = "/cgi/url_redirect.cgi";

/// `query`'s `url_name`, the page a request to [`REDIRECT`] opens: its first, as the CGI reads it.
pub fn url_name(query: Option<&str>) -> Option<&str> {
    query?.split('&').find_map(|pair| pair.strip_prefix("url_name="))
}

/// The file of `prepared` that a GET of `path`, with `query`, asks the BMC for: a script by its own path in the web
/// filesystem, whatever its query; a page by [`REDIRECT`] with its name as `url_name`. None for anything else, a
/// page's template asked for by its own path among them.
pub fn requested<'a>(prepared: &'a [Prepared], path: &str, query: Option<&str>) -> Option<&'a Prepared> {
    if path == REDIRECT {
        let wanted = format!("/page/{}.www", url_name(query)?);
        prepared.iter().find(|one| is_page(one.patch.path) && one.patch.path == wanted)
    } else {
        prepared.iter().find(|one| !is_page(one.patch.path) && one.patch.path == path)
    }
}

/// What a file the BMC served becomes on its way to the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Passed {
    /// The patch's, and what was checked to serve it.
    Patched { bytes: Vec<u8>, said: String },
    /// The BMC's own, passed through as served, and why: it isn't one the patch is for, or has the patch already.
    Original { said: String },
}

/// `served`, what the BMC answered for the file `prepared` changes, as the browser is to get it.
pub fn pass(prepared: &Prepared, served: &[u8]) -> Passed {
    match &prepared.kind {
        Kind::Script { patched } => script(&prepared.patch, patched, served),
        Kind::Page { template, patched, earlier } => page(&prepared.patch, template, patched, earlier, served),
    }
}

/// The script the BMC `served`, `patched` whole in its place only if its SHA-256 is the original's, or an earlier
/// version's of ours.
pub fn script(patch: &Patch, patched: &[u8], served: &[u8]) -> Passed {
    let sha = sha256(served);
    let whose = if sha == patch.original {
        "3.90's".to_string()
    } else if let Some(earlier) = patch.earlier.iter().find(|earlier| earlier.patched == sha) {
        format!("version {}'s of this tool", earlier.version)
    } else if sha == patch.patched {
        return Passed::Original {
            said: format!("passed through as served: it is the patch's already, SHA-256 {sha}"),
        };
    } else {
        return Passed::Original {
            said: format!(
                "NOT patched, passed through as served: its SHA-256 is {sha}, neither 3.90's {} nor an earlier version's of this tool",
                patch.original
            ),
        };
    };
    Passed::Patched { bytes: patched.to_vec(), said: format!("patched: the BMC's was {whose}, SHA-256 {sha}") }
}

/// The page the BMC `served`, patched as it passes, only where it is `template` with its tags filled in, or one of
/// `earlier`'s, and only if it then is `patched` filled in the same; passed through as served otherwise, with why.
pub fn page(patch: &Patch, template: &str, patched: &str, earlier: &[EarlierPage], served: &[u8]) -> Passed {
    edited(patch, template, patched, earlier, served)
        .unwrap_or_else(|error| Passed::Original { said: format!("NOT patched, passed through as served: {error:#}") })
}

/// [`page`]'s work: an error where the page is none that the patch is for.
fn edited(patch: &Patch, template: &str, patched: &str, earlier: &[EarlierPage], served: &[u8]) -> Result<Passed> {
    let served = std::str::from_utf8(served).context("the page isn't UTF-8")?;
    if served::fills(patched, served).is_some() {
        return Ok(Passed::Original { said: "passed through as served: the page is the patch's already".into() });
    }
    let ours = || earlier.iter().find_map(|one| Some((one, served::fills(&one.template, served)?)));
    // Whose template the page is, how many tags the CGI filled in, and 3.90's page filled in the same.
    let (whose, tags, original) = if let Some(tags) = served::fills(template, served) {
        ("3.90's".to_string(), tags, served.to_string())
    } else if let Some((one, tags)) = ours() {
        let original = one.undo.apply(served).with_context(|| format!("undoing version {}'s diff", one.version))?;
        (format!("version {}'s of this tool", one.version), tags, original)
    } else {
        bail!("the page isn't 3.90's {} with its tags filled in, nor an earlier version's of this tool", patch.path);
    };
    let diff = patch.parsed()?;
    let page = diff.apply(&original).context("applying the diff to the page as served")?;
    ensure!(
        served::fills(patched, &page).is_some(),
        "the page, edited, isn't the patch's {} with its tags filled in",
        patch.path
    );
    Ok(Passed::Patched {
        said: format!(
            "patched in flight: the BMC's {} was {whose}, its {tags} tag(s) filled in, and comes out as the patch's, {} hunk(s) applied",
            patch.path,
            diff.hunks.len()
        ),
        bytes: page.into_bytes(),
    })
}
