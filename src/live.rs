//! The patch applied to what a running BMC serves, by a proxy in front of it (`x10-ikvm-fix preview`), to try the
//! patched console in your own browser before anything is flashed. What it serves in place of the BMC's files is made
//! from your own copy of Supermicro's image, as `build` makes it ([`prepare`]):
//!
//! - **A script** the patch changes ([`script`]) is served as the patch makes it, whole, but only in place of the BMC's
//!   own whose SHA-256 is 3.90's, the original the patch is for; any other passes through as the BMC served it.
//! - **The iKVM page** ([`page`]) can't be served whole: the BMC serves it as its template with the CGI's tags filled
//!   in, the session's own `$(SID)` among them, and its CSRF script added (served.rs). So it is patched as it passes:
//!   only where it is 3.90's template, from the image, with its tags filled in; the diff applied to it as served, every
//!   line of context where the template has it; and only if it then is the patch's template filled in the same.
//!
//! A request asks for one of them ([`requested`]) by the path the BMC serves it at: a script by its own,
//! `/novnc/include/keyboard.js`; a page, `/page/<name>.www`, by `/cgi/url_redirect.cgi?url_name=<name>`.

use anyhow::{Context, Result, anyhow, ensure};

use crate::image::Image;
use crate::patch::{Firmware, Patch};
use crate::{served, sha256};

/// What the preview serves for a file the patch changes.
#[derive(Debug, Clone)]
pub enum Kind {
    /// A script, whole, as the patch makes it.
    Script { patched: Vec<u8> },
    /// A page: the image's template, 3.90's, and the patch's, made from it.
    Page { template: String, patched: String },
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
            Kind::Page {
                template: String::from_utf8(original).with_context(|| format!("the image's {}", patch.path))?,
                patched: String::from_utf8(patched).with_context(|| format!("the patch's {}", patch.path))?,
            }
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
    /// The BMC's own, passed through as served, and why it wasn't patched.
    Original { said: String },
}

/// `served`, what the BMC answered for the file `prepared` changes, as the browser is to get it.
pub fn pass(prepared: &Prepared, served: &[u8]) -> Passed {
    match &prepared.kind {
        Kind::Script { patched } => script(&prepared.patch, patched, served),
        Kind::Page { template, patched } => page(&prepared.patch, template, patched, served),
    }
}

/// The script the BMC `served`, `patched` whole in its place only if its SHA-256 is the original's.
pub fn script(patch: &Patch, patched: &[u8], served: &[u8]) -> Passed {
    let sha = sha256(served);
    if sha == patch.original {
        Passed::Patched { bytes: patched.to_vec(), said: format!("patched: the BMC's was 3.90's, SHA-256 {sha}") }
    } else {
        Passed::Original {
            said: format!("NOT patched, passed through as served: its SHA-256 is {sha}, not 3.90's {}", patch.original),
        }
    }
}

/// The page the BMC `served`, patched as it passes, only where it is `template` with its tags filled in, and only if it
/// then is `patched` filled in the same; passed through as served otherwise, with why.
pub fn page(patch: &Patch, template: &str, patched: &str, served: &[u8]) -> Passed {
    match edited(patch, template, patched, served) {
        Ok((bytes, tags, hunks)) => Passed::Patched {
            bytes,
            said: format!(
                "patched in flight: the BMC's page was 3.90's {}, its {tags} tag(s) filled in, and comes out as the patch's, {hunks} hunk(s) applied",
                patch.path
            ),
        },
        Err(error) => Passed::Original { said: format!("NOT patched, passed through as served: {error:#}") },
    }
}

/// [`page`]'s work: the page edited, how many tags the CGI filled in, and how many hunks the diff has.
fn edited(patch: &Patch, template: &str, patched: &str, served: &[u8]) -> Result<(Vec<u8>, usize, usize)> {
    let served = std::str::from_utf8(served).context("the page isn't UTF-8")?;
    let tags = served::fills(template, served)
        .ok_or_else(|| anyhow!("the page isn't 3.90's {} with its tags filled in", patch.path))?;
    let diff = patch.parsed()?;
    let page = diff.apply(served).context("applying the diff to the page as served")?;
    ensure!(
        served::fills(patched, &page).is_some(),
        "the page, edited, isn't the patch's {} with its tags filled in",
        patch.path
    );
    Ok((page.into_bytes(), tags, diff.hunks.len()))
}
