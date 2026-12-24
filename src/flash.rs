//! `flash`: an image put onto a BMC running ATEN's 3.90 (bmc.rs), as the BMC's own web interface does a firmware update,
//! Maintenance > Firmware Update, keeping its configuration, its SDR and its SSL certificate; then the result checked.
//! Each step is taken as the update's pages take it, read offline from 3.90's own web filesystem with this crate's
//! cramfs reader, and their CGIs' strings and code read from the same image, never by opening them on a BMC:
//!
//! 0. **The BMC restarted first** ([`fresh`]), as its "Unit Reset" page does it, by a session that has the update's
//!    lock, so never under another's update. Its Linux has 79 MB on the X10DRG-Q, the upload takes 32 of them, and the
//!    flash erases the system the BMC runs from. A BMC whose remote console has been used since it started, or had its
//!    screen captured, is short of memory: it throws program code out for the upload, then can't read it back. A real BMC
//!    died of that on 23 Dec 2026; in an emulator 3.90 does so when it is as short, and got through each time it had just
//!    restarted. The update goes on only once the BMC doesn't know the session from before any more: the lock alone would
//!    refuse it too, as only a restart frees it.
//! 1. **The lock.** `main_fw_update`, Maintenance > Firmware Update, whose button posts `LOCK_UPLOAD_FW.XML` to
//!    `/cgi/ipmi.cgi` and goes on only on `<LOCK_FW_UPLOAD RES="1"/>`; any other answer is another update's lock.
//! 2. **Update mode.** The lock's answer loads `topmenu_fw_update`, the menu without its menus, whose frame opens
//!    `main_fw_upload`: there the BMC stops its iKVM and other services, and only a restart brings them back, even if
//!    the update is cancelled.
//! 3. **The upload.** `main_fw_upload`'s form posts the image to `/cgi/oem_firmware_upload.cgi` as
//!    `multipart/form-data`, its file input `form1`, then the page's CSRF token. The CGI checks the image's tag and its
//!    images, and answers `main_fw_check_version` if it takes it, or a page that says why not ([`REFUSALS`]); a refusal
//!    writes nothing.
//! 4. **The versions, and the flash's start.** `main_fw_check_version` asks `UPLOAD_FW_VERSION.XML`, the image's
//!    version and the BMC's own (`<FW_VERSION NEW="0390" OLD="0390"/>`); its Start Upgrade posts `preserve_config`,
//!    `preserve_sdr` and `preserve_ssl` to `/cgi/oem_firmware_update.cgi`, each 1 where its box is checked, as all three
//!    are unless unchecked ([`update_body`]). The CGI resets the BMC's settings to their defaults for a 0 in
//!    `preserve_config`, deletes the SDR for a 0 in `preserve_sdr`, and deletes the SSL certificate for a 0 in
//!    `preserve_ssl`, or for no `preserve_ssl` at all; then it forks the flash. Its answer may not end while the flash
//!    runs, and the page doesn't wait for it: 1 s after the post it goes on to `main_fw_upgrade`, and so does this.
//!    What the BMC's web server needs must be in its memory before the erase reaches it. Up to version 0.2.0 this waited
//!    60 s for that answer: on 23 Dec 2026 a BMC crashed as this then opened a connection, the TLS code it needed thrown
//!    out and erased.
//! 5. **The flash.** `main_fw_upgrade` asks `/cgi/upgrade_process.cgi` with `fwtype=0` every 3 s, 6 s each at most,
//!    its answer `<IPMI><percent>N</percent></IPMI>` ([`progress`]), until it reads 100; that asking, an
//!    administrator's, has the BMC restart onto the new firmware. A BMC that already runs this tool's firmware, and can't
//!    hold the system it runs in memory, erases nothing, says 255 there, and restarts by itself ([`REFUSED`]).
//! 6. **The restart**, waited for over HTTPS: a new connection every 10 s until the BMC no longer answers, 5 minutes at
//!    most, then every 20 s until it answers again, 10 minutes at most ([`Timing::BMC`]); sparse, so that a network's
//!    intrusion prevention doesn't take it for a scan.
//! 7. **The check** ([`verify`]). Redfish's Managers/1 reads 3.90; keyboard.js, input.js and display.js are the
//!    image's by their SHA-256, and the iKVM page is the image's template with its tags filled in, as live.rs reasons
//!    about it (crate::served); the BMC signs in with the same login and serves the certificate it served before the
//!    flash.
//!
//! The image ([`checked`]) is Supermicro's 3.90 by its SHA-256, to flash it back, or a build whose report beside it
//! gives its size and SHA-256; and it passes the checks `check` makes: it reads whole, every CRC-32, the uImage's,
//! both cramfs's and the footer, version 3.90; a repack with no change is the same bytes; each file the patch changes
//! is the patch's in a build, 3.90's own in the original; the key table matches its keymap. Anything else is refused.
//!
//! Without `--write`, the dry run ([`dry_run`]): the image checked; signed in, what the BMC runs and whether an update
//! is under way read from its Redfish service, signed out; and each step `--write` would take said with its request
//! ([`plan`]), none of the update's pages touched. Each step is logged with its HTTP status; never the login, a cookie
//! nor a CSRF token, nor a page's text, which ends with one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::StatusCode;

use crate::bmc::{self, Bmc, Login, RESET_CGI, RESET_PAGE, ajax_body, element, encode_uri_component};
use crate::image::{Files, Image};
use crate::patch::{self, BUILT_BY, Firmware};
use crate::preview::Log;
use crate::time::{js_date, now};
use crate::{served, sha256, tls};

/// The firmware this flash is for, the BMC's and the image's alike: 3.90 over 3.90 alone, its settings the same.
pub const VERSION: &str = "3.90";

/// The update's pages, by their `url_name`, in the order the web interface opens them: Maintenance > Firmware Update,
/// whose button takes the lock; the menu without its menus, which the lock's answer loads; in its frame, the upload
/// page, which puts the BMC in update mode; and, after the flash's start, the progress page.
pub const UPDATE_PAGE: &str = "main_fw_update";
pub const TOPMENU_PAGE: &str = "topmenu_fw_update";
pub const UPLOAD_PAGE: &str = "main_fw_upload";
pub const UPGRADE_PAGE: &str = "main_fw_upgrade";

/// Where the pages' scripts ask their questions, and the two the flash asks: the lock, and the versions.
pub const IPMI_CGI: &str = "/cgi/ipmi.cgi";
pub const LOCK: &str = "LOCK_UPLOAD_FW.XML";
pub const VERSIONS: &str = "UPLOAD_FW_VERSION.XML";

/// The update's CGIs: the upload, the flash's start, and its progress.
pub const UPLOAD_CGI: &str = "/cgi/oem_firmware_upload.cgi";
pub const UPDATE_CGI: &str = "/cgi/oem_firmware_update.cgi";
pub const PROGRESS_CGI: &str = "/cgi/upgrade_process.cgi";

/// The upload form's file input, as main_fw_upload names it.
pub const FILE_FIELD: &str = "form1";

/// The largest file the upload page takes, 33 MiB.
pub const UPLOAD_LIMIT: usize = 33 * 1024 * 1024;

/// Redfish's BMC, whose `FirmwareVersion` is what it runs, and its firmware inventory's BMC, which says whether an
/// update is under way where it answers: an X10DRG-Q on 3.90 answered it 403 Forbidden on 14 Dec 2026, so there the
/// lock, the update's first step, is what says it, as for its own page.
pub const MANAGER: &str = "/redfish/v1/Managers/1";
pub const INVENTORY: &str = "/redfish/v1/UpdateService/SmcFirmwareInventory/BMC";

/// A page the upload CGI answers with when it refuses an image: its name, a line the page says, and what the CGI's own
/// log says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub page: &'static str,
    pub says: &'static str,
    pub why: &'static str,
}

/// The upload's refusals, each page as 3.90's web filesystem has it: only `chk2` takes the lock again, for another
/// file; the others sign out.
pub const REFUSALS: &[Refusal] = &[
    Refusal { page: "fw_upload_chk1", says: "Another user is updating!", why: "another user is updating" },
    Refusal {
        page: "fw_upload_chk2",
        says: "Update package type mismatch!",
        why: "can't find any images in the fw image you just uploaded",
    },
    Refusal {
        page: "fw_upload_chk3",
        says: "This update package is not compatible with your system configuration.",
        why: "prohibit the user from updating this fw image",
    },
    Refusal {
        page: "fw_upload_chk4",
        says: "Update package verification failed!",
        why: "signature verification failed on this fw image",
    },
    Refusal {
        page: "fw_upload_chk5",
        says: "downgrade to this update package version!",
        why: "prohibit the user from downgrading this fw image",
    },
];

/// How long each wait lasts, and how often the BMC is asked.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long the upload may take, the BMC's checks of the image with it.
    pub upload_within: Duration,
    /// How long the answer to the flash's start is waited for before the progress page is opened all the same.
    pub start_within: Duration,
    /// How often the progress is asked, and how long each asking may take.
    pub progress_every: Duration,
    pub progress_within: Duration,
    /// How long the flash may take, and how many askings in a row may fail before the BMC is taken for gone.
    pub flash_within: Duration,
    pub progress_failures: u32,
    /// As the BMC restarts, how often and how long it is looked for going away, then for coming back, a new HTTPS
    /// connection each time; and how long it may take to answer one of them.
    pub away_every: Duration,
    pub away_within: Duration,
    pub back_every: Duration,
    pub back_within: Duration,
    pub answer_within: Duration,
    /// How long it is left once it answers again before it is checked; and if a check can't be made yet, how many times
    /// it is tried, and how far apart.
    pub settle: Duration,
    pub verify_tries: u32,
    pub verify_every: Duration,
}

impl Timing {
    /// The real BMC's: the 1 s after which the start's page goes on to the progress page, answered or not; the progress
    /// page's own 3 s and 6 s; 20 minutes for the flash, and 20 failed askings in a row, a
    /// minute, as the page's own warning counts them; then 5 minutes to go away and 10 to come back, and a minute to
    /// settle, as its page waits a minute before it opens the login page again.
    pub const BMC: Timing = Timing {
        upload_within: Duration::from_secs(300),
        start_within: Duration::from_secs(1),
        progress_every: Duration::from_secs(3),
        progress_within: Duration::from_secs(6),
        flash_within: Duration::from_secs(20 * 60),
        progress_failures: 20,
        away_every: Duration::from_secs(10),
        away_within: Duration::from_secs(5 * 60),
        back_every: Duration::from_secs(20),
        back_within: Duration::from_secs(10 * 60),
        answer_within: Duration::from_secs(10),
        settle: Duration::from_secs(60),
        verify_tries: 4,
        verify_every: Duration::from_secs(30),
    };
}

fn say(log: &Log, line: impl Into<String>) {
    log(line.into())
}

/// A request's line: what was asked, and the HTTP status it was answered with.
fn step(log: &Log, asked: &str, status: StatusCode) {
    say(log, format!("done {asked}: HTTP {}", status.as_u16()));
}

/// Minutes or seconds, as a line says a wait.
fn waited(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 120 && seconds.is_multiple_of(60) {
        format!("{} minutes", seconds / 60)
    } else {
        format!("{} s", duration.as_secs_f64())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The image.

/// Whose the image is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Supermicro's own 3.90, by its SHA-256: flashed to put 3.90 back.
    Original,
    /// A build of the patch, as its report beside it vouches.
    Built { report: PathBuf },
}

/// The image to flash, checked, and what the BMC is to serve once it runs it.
#[derive(Debug, Clone)]
pub struct Checked {
    pub bytes: Vec<u8>,
    /// Its file name, which the upload's form sends.
    pub name: String,
    pub sha256: String,
    pub kind: Kind,
    /// Its version as `UPLOAD_FW_VERSION.XML` writes it: `0390`.
    pub version_code: String,
    /// The scripts the patch changes, each by its path and the SHA-256 of the image's own.
    pub scripts: Vec<(String, String)>,
    /// The pages the patch changes, each by its `url_name` and the image's template of it.
    pub pages: Vec<(String, String)>,
    /// What was checked, a line each.
    pub said: Vec<String>,
}

/// The size and SHA-256 a build's report gives its image, in its line `ok the patched image: N bytes, SHA-256 X; …`.
pub fn reported(report: &str) -> Option<(usize, String)> {
    let line = report.lines().rev().find_map(|line| line.strip_prefix("ok the patched image: "))?;
    let (size, rest) = line.split_once(" bytes, SHA-256 ")?;
    let sha =
        rest.get(..64).filter(|sha| sha.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))?;
    (rest.len() == 64 || rest[64..].starts_with(';')).then_some(())?;
    Some((size.parse().ok()?, sha.to_string()))
}

/// The image at `path`, to be flashed for `firmware`, checked: Supermicro's own by its SHA-256, or a build whose report
/// beside it (`path` ending .txt in place of .bin, as `build` writes them) gives its size and SHA-256; read whole, every
/// CRC-32 and ATEN's footer, version [`VERSION`]; a repack with no change the same bytes; each file the patch changes
/// the patch's in a build, 3.90's own in Supermicro's; and the patch's key table checked against its keymap. An error
/// says why it is refused.
pub fn checked(path: &Path, firmware: &Firmware) -> Result<Checked> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?
        .to_string();
    ensure!(name.ends_with(".bin"), "{name}: the upload page takes a file whose name ends .bin alone");
    ensure!(
        name.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\'),
        "{name}: a file name the upload's form can't carry as it is"
    );
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        bytes.len() <= UPLOAD_LIMIT,
        "{name} is {} bytes, more than the upload page takes, {UPLOAD_LIMIT}",
        bytes.len()
    );
    let sha = sha256(&bytes);
    let mut said = Vec::new();
    let kind = if sha == firmware.bin_sha256 {
        said.push(format!(
            "ok the image {name} is Supermicro's own {}: {} bytes, SHA-256 {sha}",
            firmware.bin_name,
            bytes.len()
        ));
        Kind::Original
    } else {
        let report_path = path.with_extension("txt");
        let report = std::fs::read_to_string(&report_path).with_context(|| {
            format!(
                "{name}, SHA-256 {sha}, isn't Supermicro's {}, and no build's report is beside it: reading {}",
                firmware.bin_name,
                report_path.display()
            )
        })?;
        let header = format!("{}{BUILT_BY}", firmware.name);
        ensure!(
            report.starts_with(&header),
            "{} isn't a report of `x10-ikvm-fix build` for {}",
            report_path.display(),
            firmware.name
        );
        let (size, vouched) = reported(&report).ok_or_else(|| {
            anyhow!("{} gives no line \"ok the patched image: N bytes, SHA-256 …\"", report_path.display())
        })?;
        ensure!(
            size == bytes.len() && vouched == sha,
            "{name} is {} bytes, SHA-256 {sha}; its report, {}, gives {size} bytes, SHA-256 {vouched}",
            bytes.len(),
            report_path.display()
        );
        said.push(format!(
            "ok the image {name} is the build its report {} gives: {size} bytes, SHA-256 {sha}",
            report_path.display()
        ));
        Kind::Built { report: report_path }
    };

    let image = Image::parse(&bytes).context("the image doesn't read whole")?;
    let version = format!("{}.{:02x}", image.footer.major, image.footer.minor);
    ensure!(
        version == VERSION,
        "the image's footer gives version {version}, not {VERSION}: this flash is for {VERSION} over {VERSION} alone"
    );
    said.push(format!(
        "ok it reads whole: every image's CRC-32, the uImage's, both cramfs's and ATEN's footer, version {version}"
    ));
    let (same, _) = image.rebuild(&Files::default()).context("repacking the image with no change")?;
    ensure!(same == bytes, "a repack of the image with no change isn't the same bytes");
    said.push(format!("ok a repack with no change is the same {} bytes", bytes.len()));
    for patch in firmware.patches {
        let file = image.web.read(patch.path)?;
        match kind {
            Kind::Original => ensure!(
                sha256(&file) == patch.original,
                "the image's {} isn't 3.90's own, SHA-256 {}",
                patch.path,
                patch.original
            ),
            Kind::Built { .. } => ensure!(
                sha256(&file) == patch.patched,
                "the image's {} isn't the patch's, SHA-256 {}",
                patch.path,
                patch.patched
            ),
        }
    }
    for change in firmware.changes {
        let sha = sha256(&image.root.read(change.path)?);
        let (wanted, whose) = match kind {
            Kind::Original => (change.original, "3.90's own"),
            Kind::Built { .. } => (change.changed, "the patch's"),
        };
        ensure!(sha == wanted, "the image's {} has the SHA-256 {sha}, not {wanted}, {whose}", change.path);
    }
    let whose = if kind == Kind::Original { "3.90's own" } else { "the patch's" };
    let changes = firmware.changes.iter().map(|change| change.path);
    let paths: Vec<&str> = firmware.patches.iter().map(|patch| patch.path).chain(changes).collect();
    said.push(format!("ok the {} files the patch changes are {whose}: {}", paths.len(), paths.join(", ")));
    said.push(format!("ok {}", patch::key_table(&image, firmware)?));

    let mut scripts = Vec::new();
    let mut pages = Vec::new();
    for patch in firmware.patches {
        let file = image.web.read(patch.path)?;
        match patch.path.strip_prefix("/page/").and_then(|page| page.strip_suffix(".www")) {
            Some(page) => pages.push((
                page.to_string(),
                String::from_utf8(file).with_context(|| format!("the image's {}", patch.path))?,
            )),
            None => scripts.push((patch.path.to_string(), sha256(&file))),
        }
    }
    let version_code = format!("{:02x}{:02x}", image.footer.major, image.footer.minor);
    Ok(Checked { name, sha256: sha, kind, version_code, scripts, pages, said, bytes })
}

// ---------------------------------------------------------------------------------------------------------------------
// What the BMC sends, and is sent.

/// The attribute `name` of the element `tag`'s `attributes`.
fn attribute<'a>(attributes: &'a [(String, String)], tag: &str, name: &str) -> Result<&'a str> {
    attributes
        .iter()
        .find(|(found, _)| found == name)
        .map(|(_, value)| value.as_str())
        .ok_or_else(|| anyhow!("the IPMI's {tag} has no {name}"))
}

/// `xml`, the BMC's answer to `LOCK_UPLOAD_FW.XML`: whether the lock is this session's, its `LOCK_FW_UPLOAD`'s `RES`
/// "1", as main_fw_update reads it.
pub fn lock_granted(xml: &str) -> Result<bool> {
    let lock = element(xml, "LOCK_FW_UPLOAD").with_context(|| format!("the IPMI's answer to {LOCK}"))?;
    Ok(attribute(&lock, "LOCK_FW_UPLOAD", "RES")? == "1")
}

/// `xml`, the BMC's answer to `UPLOAD_FW_VERSION.XML`: the uploaded image's version and the BMC's own, as it writes
/// them, `0390`, its `FW_VERSION`'s `NEW` and `OLD`.
pub fn fw_versions(xml: &str) -> Result<(String, String)> {
    let versions = element(xml, "FW_VERSION").with_context(|| format!("the IPMI's answer to {VERSIONS}"))?;
    Ok((attribute(&versions, "FW_VERSION", "NEW")?.to_string(), attribute(&versions, "FW_VERSION", "OLD")?.to_string()))
}

/// A version as main_fw_check_version shows it: `0390` as `03.90`.
pub fn shown(version: &str) -> String {
    match (version.get(..2), version.get(2..)) {
        (Some(major), Some(minor)) => format!("{major}.{minor}"),
        _ => version.to_string(),
    }
}

/// `xml`, upgrade_process.cgi's answer: the flash's progress, in percent, as main_fw_upgrade reads it, the text
/// within its root element, `<IPMI><percent>42</percent></IPMI>`. Its CGI says 100 for anything from 100 to 109.
pub fn progress(xml: &str) -> Result<u32> {
    let mut text = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        let end = rest[start..].find('>').ok_or_else(|| anyhow!("the progress's answer has a tag that doesn't end"))?;
        rest = &rest[start + end + 1..];
    }
    text.push_str(rest);
    let text = text.trim();
    text.parse::<u32>().map_err(|_| anyhow!("the progress's answer holds {text:?}, not a number"))
}

/// What the upload's answer is: the page that takes the image, a refusal, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploaded {
    /// main_fw_check_version: the image taken, uploaded and not written.
    Taken,
    Refused(Refusal),
    Neither,
}

/// `page`, the upload CGI's answer: main_fw_check_version, which asks `UPLOAD_FW_VERSION.XML` and posts to
/// oem_firmware_update.cgi, if it took the image; else the refusal it is, by the line it says.
pub fn uploaded(page: &str) -> Uploaded {
    if page.contains(VERSIONS) && page.contains(UPDATE_CGI) {
        return Uploaded::Taken;
    }
    REFUSALS
        .iter()
        .find(|refusal| page.contains(refusal.says))
        .map_or(Uploaded::Neither, |refusal| Uploaded::Refused(*refusal))
}

/// What main_fw_check_version's Start Upgrade posts to oem_firmware_update.cgi at `at`, through Prototype's
/// `Ajax.Request`, its three boxes checked: Preserve Configuration, Preserve SDR and Preserve SSL, each 1.
pub fn update_body(at: i64) -> String {
    format!("preserve_config=1&preserve_sdr=1&preserve_ssl=1&timeStamp={}", encode_uri_component(&js_date(at)))
}

/// What main_fw_upgrade posts to upgrade_process.cgi at `at`: the BMC's firmware, type 0.
pub fn progress_body(at: i64) -> String {
    format!("fwtype=0&time_stamp={}", encode_uri_component(&js_date(at)))
}

/// What Redfish's firmware inventory says of the BMC's own: whether an update is under way, its `Status.State`
/// "Updating", or its `UpdateStatus` an image uploaded and waiting ("ReadyToUpdate") or a progress ("UpdateProgress",
/// "42%"); and its words for it.
pub fn update_state(inventory: &serde_json::Value) -> (bool, String) {
    let state = inventory["Status"]["State"].as_str();
    let status = inventory["UpdateStatus"].as_str();
    let under_way = state == Some("Updating")
        || status.is_some_and(|status| matches!(status, "ReadyToUpdate" | "UpdateProgress") || status.ends_with('%'));
    let quoted = |value: Option<&str>| value.map_or("not given".to_string(), |value| format!("{value:?}"));
    (under_way, format!("its Status.State {}, its UpdateStatus {}", quoted(state), quoted(status)))
}

// ---------------------------------------------------------------------------------------------------------------------
// The steps.

/// The steps `--write` takes to flash `checked` at the BMC at `url`, each with its request, in a line.
pub fn plan(checked: &Checked, url: &str, timing: &Timing) -> Vec<String> {
    let redirect = "GET /cgi/url_redirect.cgi?url_name=";
    let scripts: Vec<&str> = checked.scripts.iter().map(|(path, _)| path.as_str()).collect();
    let pages: Vec<String> = checked.pages.iter().map(|(page, _)| format!("{redirect}{page}")).collect();
    vec![
        format!(
            "0. the restart first: the lock as in step 1, so never under another's update; then {redirect}{RESET_PAGE}, GET /cgi/op.cgi and POST {RESET_CGI}, \
             its \"Unit Reset\"; gone and back as in step 7; then {}, and on only if the BMC doesn't know that session any more, as one that has \
             restarted doesn't. The upload needs nearly all the memory the BMC has, and one whose remote console has been used may not have it",
            waited(timing.settle)
        ),
        format!(
            "1. the lock: {redirect}{UPDATE_PAGE}, then POST {IPMI_CGI} {LOCK}=(0,0)&time_stamp=…, on only if it answers <LOCK_FW_UPLOAD RES=\"1\"/>"
        ),
        format!(
            "2. update mode: {redirect}{TOPMENU_PAGE}, then {redirect}{UPLOAD_PAGE}: the BMC stops its iKVM and other services, and only its restart \
             brings them back, even if the update goes no further"
        ),
        format!(
            "3. the upload: POST {UPLOAD_CGI}, multipart/form-data, {FILE_FIELD} = {} ({} bytes, application/octet-stream), then CSRF_TOKEN; on only if \
             it answers main_fw_check_version, and a refusal ({}) stops it, nothing written",
            checked.name,
            checked.bytes.len(),
            REFUSALS.iter().map(|refusal| refusal.page).collect::<Vec<_>>().join(", ")
        ),
        format!(
            "4. the versions: POST {IPMI_CGI} {VERSIONS}=(0,0)&time_stamp=…, on only if its NEW is {}",
            checked.version_code
        ),
        format!(
            "5. the flash's start: POST {UPDATE_CGI} preserve_config=1&preserve_sdr=1&preserve_ssl=1&timeStamp=…: Preserve Configuration, Preserve SDR \
             and Preserve SSL all kept; on after {}, answered or not, as its page goes on",
            waited(timing.start_within)
        ),
        format!(
            "6. the flash: {redirect}{UPGRADE_PAGE}, then POST {PROGRESS_CGI} fwtype=0&time_stamp=… every {}, each {} at most, until it reads 100, {} at most",
            waited(timing.progress_every),
            waited(timing.progress_within),
            waited(timing.flash_within)
        ),
        format!(
            "7. the restart: GET {url}/ on a new connection every {} until it doesn't answer, {} at most, then every {} until it answers again, {} at most",
            waited(timing.away_every),
            waited(timing.away_within),
            waited(timing.back_every),
            waited(timing.back_within)
        ),
        format!(
            "8. the check, after {}: GET {MANAGER}, FirmwareVersion {VERSION}; POST /cgi/login.cgi, the same login; {}; GET {}, each the image's by its \
             SHA-256; the certificate served the one served before; GET /cgi/logout.cgi",
            waited(timing.settle),
            pages.join(", "),
            scripts.join(", ")
        ),
    ]
}

/// What the BMC runs, and whether an update is under way, from its Redfish service, signed in apart from the web
/// interface: whether a flash of `checked` may start, each reading said.
async fn ready(login: &Login, log: &Log) -> Result<bool> {
    let manager = bmc::redfish(login, MANAGER).await?;
    say(log, format!("done GET {MANAGER}: HTTP 200"));
    let version =
        manager["FirmwareVersion"].as_str().ok_or_else(|| anyhow!("Redfish's {MANAGER} gives no FirmwareVersion"))?;
    let mut ready = true;
    if version == VERSION {
        say(log, format!("ok the BMC runs {version}"));
    } else {
        say(
            log,
            format!("NOT OK the BMC runs {version}, not {VERSION}: this flash is for {VERSION} over {VERSION} alone"),
        );
        ready = false;
    }
    match bmc::redfish(login, INVENTORY).await {
        Ok(inventory) => {
            say(log, format!("done GET {INVENTORY}: HTTP 200"));
            match update_state(&inventory) {
                (true, said) => {
                    say(log, format!("NOT OK an update is under way: {said}"));
                    ready = false;
                }
                (false, said) => say(log, format!("ok no update is under way: {said}")),
            }
        }
        Err(error) => {
            say(log, format!("note: whether an update is under way isn't known before the lock, which says: {error:#}"))
        }
    }
    Ok(ready)
}

/// `flash --image IMAGE`, the dry run: the image checked for `firmware`; signed in to the BMC at
/// `login`, what it runs and whether an update is under way read, signed out; and each step `--write` would take said.
/// Whether `--write` would start, each step into `log`.
pub async fn dry_run(login: &Login, image: &Path, firmware: &Firmware, timing: &Timing, log: &Log) -> Result<bool> {
    let checked = match checked(image, firmware) {
        Ok(checked) => checked,
        Err(error) => {
            say(log, format!("NOT OK the image is refused: {error:#}"));
            say(log, "Nothing was sent to the BMC");
            return Ok(false);
        }
    };
    checked.said.iter().for_each(|line| say(log, line.as_str()));
    let bmc = Bmc::login(login).await?;
    say(log, "done POST /cgi/login.cgi: signed in");
    let readiness = ready(login, log).await;
    bmc.logout(now()).await?;
    say(log, "done GET /cgi/logout.cgi: signed out");
    let ready = readiness?;
    say(
        log,
        format!(
            "Would, with --write, flash {} onto the BMC at {} as its own web interface does a firmware update, Maintenance > Firmware Update:",
            checked.name, login.url
        ),
    );
    plan(&checked, &login.url, timing).iter().for_each(|line| say(log, format!("  {line}")));
    say(
        log,
        if ready {
            "Nothing was written: no update page was opened"
        } else {
            "Nothing was written, and --write would start nothing: see NOT OK above"
        },
    );
    Ok(ready)
}

/// How far a flash got, for what the BMC is left with if it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Nothing,
    Locked,
    UpdateMode,
    Uploaded,
    Flashing,
}

impl Stage {
    fn left(self) -> &'static str {
        match self {
            Stage::Nothing => "Nothing was written: the update wasn't begun",
            Stage::Locked => {
                "Nothing was written. The update lock was this session's, which the BMC's restart frees: if another try finds it taken, restart the BMC, \
                 Maintenance > Unit Reset in its web interface"
            }
            Stage::UpdateMode | Stage::Uploaded => {
                "Nothing was written. The BMC is in update mode, its iKVM and other services stopped, as its own web interface leaves it after a refusal or \
                 a cancel: only its restart brings them back, Maintenance > Unit Reset in its web interface"
            }
            Stage::Flashing => {
                "The flash was started: don't restart the BMC nor take the server's power while it may still be writing"
            }
        }
    }
}

/// How the flash's steps ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flashed {
    /// Stopped before anything was written, why said.
    Stopped,
    /// The progress read 100 %.
    Done,
    /// The progress read this, more than 100: the update failed ([`REFUSED`]).
    Refused(u32),
    /// The BMC stopped answering after this progress, and is taken for restarting.
    Lost(Option<u32>),
    /// No end within the time given, this the last progress read.
    TimedOut(Option<u32>),
}

/// What a progress of more than 100, 255, means: what a BMC that runs this tool's firmware says when it can't hold the
/// system it runs in memory (hold/; library.rs), and how 3.90 itself marks an update that failed.
pub const REFUSED: &str = "that is how it says that its update failed. A BMC that already runs this tool's firmware says it when it can't hold the system it runs in memory: then it has erased nothing, and restarts by itself onto what it ran before, which frees its memory. Once it is back, run this again";

/// What to do if the BMC doesn't come back, as the README's "The way back" gives it.
pub fn recovery(firmware: &Firmware) -> String {
    format!(
        "Recovery, as the README's \"The way back\" gives it:\n\
         \x20 1. Wait 5 minutes more, then take the server's power away and back, as Supermicro's note says for a BMC that doesn't come back.\n\
         \x20 2. If its web interface comes back but the BMC misbehaves, flash Supermicro's original 3.90 back the same way: `x10-ikvm-fix flash \
         --image {} --bmc https://BMC --user USER --write`, the .bin in Supermicro's zip ({}), SHA-256 {}.\n\
         \x20 3. If it doesn't come back, the update was cut short, and once its power has been away the BMC's boot loader waits for a firmware: on \
         the server itself, through the BMC's KCS interface, Supermicro's AwUpdate from the same zip (AlUpdate on Linux) gives it one: \
         `AwUpdate.exe -f {} -i kcs -r y`, -r y keeping the settings.\n\
         \x20 4. The last resort: an SPI programmer on the BMC's flash chip (a Macronix MX25L25635E on the X10DRG-Q), writing 3.90's own image back.",
        firmware.bin_name, firmware.zip_url, firmware.bin_sha256, firmware.bin_name
    )
}

/// The flash's start, asked on a task of its own, so that its answer isn't waited for; the task ends with this.
struct Start(tokio::task::JoinHandle<Result<(StatusCode, String)>>);

impl Drop for Start {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `answer`, the BMC's to the flash's start, into `log`: whether to follow the flash. Only main_fw_reset, the page for no
/// image uploaded, says that nothing started. After an HTTP error, or no answer, the flash may be running all the same,
/// and the start's own page goes on to the progress page whatever it is answered.
fn started(answer: Result<(StatusCode, String)>, log: &Log) -> bool {
    let (status, text) = match answer {
        Ok(answer) => answer,
        Err(error) => {
            say(log, format!("note: no answer to the flash's start ({error:#}): its progress says whether it started"));
            return true;
        }
    };
    step(log, &format!("POST {UPDATE_CGI} preserve_config=1&preserve_sdr=1&preserve_ssl=1"), status);
    if text.contains("BMCReset.cgi") {
        say(
            log,
            "NOT OK the BMC didn't start the flash: it answered with main_fw_reset, its page that restarts it, as for no image uploaded",
        );
        return false;
    }
    if status.is_success() {
        say(log, "ok the flash started, Preserve Configuration, Preserve SDR and Preserve SSL all kept");
    } else {
        say(log, "note: the flash's start was answered with an error: its progress says whether it started");
    }
    true
}

/// The request that opens the page `name`, as a line says it.
fn page(name: &str) -> String {
    format!("GET /cgi/url_redirect.cgi?url_name={name}")
}

/// How long the BMC may take over a question.
const QUESTION: Duration = Duration::from_secs(60);

/// The update's lock, asked as main_fw_update's button asks it: whether it is this session's.
async fn lock(bmc: &mut Bmc, log: &Log) -> Result<bool> {
    let (status, _) = bmc.visit(UPDATE_PAGE).await?;
    step(log, &page(UPDATE_PAGE), status);
    ensure!(status.is_success(), "the BMC answered {UPDATE_PAGE} with HTTP {status}");
    let (status, xml) = bmc.post(IPMI_CGI, ajax_body(LOCK, now()), QUESTION).await?;
    step(log, &format!("POST {IPMI_CGI} {LOCK}"), status);
    ensure!(status.is_success(), "the BMC answered {LOCK} with HTTP {status}");
    let granted = lock_granted(&xml)?;
    say(
        log,
        if granted {
            "ok the update lock is this session's"
        } else {
            "NOT OK the BMC's update lock is taken: another update is under way (main_fw_update's \"occupied\")"
        },
    );
    Ok(granted)
}

/// The BMC at `login` restarted before the update, by a session that has its update lock, so never under another's
/// update, as its "Unit Reset" page restarts it; then waited for. Whether it has restarted.
///
/// Its Linux has 79 MB on the X10DRG-Q, and the update's upload takes 32 MB of them. One whose remote console has been used
/// since it started may not have that much to spare: its console server takes up to 17.6 MB for a picture, and its web
/// server keeps the memory a screenshot went through until it restarts. So it throws program code out of its memory, to be
/// read again from its flash when next needed, and the update then erases that flash. On 23 Dec 2026 a BMC died so, its
/// init's own code gone. One just restarted throws nothing out.
///
/// That it went away and came back isn't enough: one so short of memory may be too slow to answer for a while, and that
/// looks the same. So it must also have forgotten the session from before its reset, as only a restart makes it.
async fn fresh(login: &Login, timing: &Timing, log: &Log) -> Result<bool> {
    let mut bmc = Bmc::login(login).await?;
    say(log, "done POST /cgi/login.cgi: signed in");
    let locked = match ready(login, log).await {
        Ok(true) => lock(&mut bmc, log).await,
        other => other,
    };
    let left = "Nothing was written, and the BMC wasn't restarted";
    match locked {
        Ok(true) => {}
        Ok(false) => {
            match bmc.logout(now()).await {
                Ok(()) => say(log, "done GET /cgi/logout.cgi: signed out"),
                Err(error) => say(log, format!("note: signing out: {error:#}")),
            }
            say(log, left);
            return Ok(false);
        }
        Err(error) => {
            say(log, format!("NOT OK {error:#}"));
            let _ = bmc.logout(now()).await;
            say(log, left);
            return Ok(false);
        }
    }
    let before = bmc.clone();
    match bmc.reset(now()).await {
        Ok(answer) => say(log, format!("done POST {RESET_CGI}, its \"Unit Reset\", before the update: {answer}")),
        Err(error) => {
            say(log, format!("NOT OK the BMC isn't restarted, so nothing is flashed: {error:#}"));
            say(log, Stage::Locked.left());
            return Ok(false);
        }
    }
    match restarted(&login.url, false, "its reset", timing, log).await {
        Restart::Back => tokio::time::sleep(timing.settle).await,
        Restart::Never => {
            say(log, Stage::Locked.left());
            return Ok(false);
        }
        Restart::Gone => {
            say(log, Stage::Nothing.left());
            return Ok(false);
        }
    }
    let known = tried(timing, log, "asking with the session from before its reset", || before.known(UPDATE_PAGE)).await;
    match known {
        Ok(false) => {
            say(log, "ok the BMC has restarted: it doesn't know the session from before its reset any more");
            return Ok(true);
        }
        Ok(true) => say(
            log,
            "NOT OK the BMC still knows the session from before its reset: it was slow to answer, and hasn't restarted",
        ),
        Err(error) => say(log, format!("NOT OK whether the BMC has restarted can't be told: {error:#}")),
    }
    say(log, Stage::Locked.left());
    Ok(false)
}

/// The flash's steps, signed in as `bmc`, as the update's pages take them, `stage` kept as they go.
async fn steps(bmc: &mut Bmc, stage: &mut Stage, checked: &Checked, timing: &Timing, log: &Log) -> Result<Flashed> {
    // 1. The lock.
    if !lock(bmc, log).await? {
        return Ok(Flashed::Stopped);
    }
    *stage = Stage::Locked;

    // 2. Update mode, as the lock's answer loads it.
    let (status, _) = bmc.visit(TOPMENU_PAGE).await?;
    step(log, &page(TOPMENU_PAGE), status);
    ensure!(status.is_success(), "the BMC answered {TOPMENU_PAGE} with HTTP {status}");
    *stage = Stage::UpdateMode;
    let (status, upload) = bmc.visit(UPLOAD_PAGE).await?;
    step(log, &page(UPLOAD_PAGE), status);
    ensure!(status.is_success(), "the BMC answered {UPLOAD_PAGE} with HTTP {status}");
    ensure!(
        upload.contains(UPLOAD_CGI) && upload.contains(&format!("name=\"{FILE_FIELD}\"")),
        "the BMC answered {UPLOAD_PAGE} with a page of {} bytes that isn't the upload's",
        upload.len()
    );
    say(log, "ok the BMC is in update mode, its upload page open");

    // 3. The upload, as main_fw_upload's form posts it.
    let (status, answer) =
        bmc.submit_file(UPLOAD_CGI, FILE_FIELD, &checked.name, &checked.bytes, timing.upload_within).await?;
    step(
        log,
        &format!(
            "POST {UPLOAD_CGI}, multipart/form-data: {FILE_FIELD} = {}, {} bytes, then CSRF_TOKEN",
            checked.name,
            checked.bytes.len()
        ),
        status,
    );
    ensure!(status.is_success(), "the BMC answered the upload with HTTP {status}");
    match uploaded(&answer) {
        Uploaded::Taken => *stage = Stage::Uploaded,
        Uploaded::Refused(refusal) => {
            say(
                log,
                format!(
                    "NOT OK the BMC refused the image, answering {}: \"{}\" (its CGI: \"{}\")",
                    refusal.page, refusal.says, refusal.why
                ),
            );
            return Ok(Flashed::Stopped);
        }
        Uploaded::Neither => bail!(
            "the BMC answered the upload with a page of {} bytes, neither main_fw_check_version nor a refusal",
            answer.len()
        ),
    }
    say(log, "ok the BMC took the image: it answered main_fw_check_version, the image uploaded and not written");

    // 4. The versions, then the flash's start, as main_fw_check_version asks them.
    let (status, xml) = bmc.post(IPMI_CGI, ajax_body(VERSIONS, now()), QUESTION).await?;
    step(log, &format!("POST {IPMI_CGI} {VERSIONS}"), status);
    ensure!(status.is_success(), "the BMC answered {VERSIONS} with HTTP {status}");
    let (new, old) = fw_versions(&xml)?;
    if new != checked.version_code {
        say(
            log,
            format!(
                "NOT OK the BMC reads the image as {}, not {}: not flashed",
                shown(&new),
                shown(&checked.version_code)
            ),
        );
        return Ok(Flashed::Stopped);
    }
    say(log, format!("ok the BMC reads the image as {}, its own firmware as {}", shown(&new), shown(&old)));
    *stage = Stage::Flashing;
    let (starter, within) = (bmc.clone(), timing.flash_within);
    let mut start = Start(tokio::spawn(async move { starter.post(UPDATE_CGI, update_body(now()), within).await }));
    let mut answered = false;
    match tokio::time::timeout(timing.start_within, &mut start.0).await {
        Ok(answer) => {
            answered = true;
            if !started(answer?, log) {
                *stage = Stage::Uploaded;
                return Ok(Flashed::Stopped);
            }
        }
        Err(_) => say(
            log,
            format!(
                "note: the flash's start isn't answered within {}: on to its progress, as its page goes on",
                waited(timing.start_within)
            ),
        ),
    }

    // 5. The flash, followed as main_fw_upgrade follows it.
    match bmc.visit(UPGRADE_PAGE).await {
        Ok((status, _)) => step(log, &page(UPGRADE_PAGE), status),
        Err(error) => {
            say(log, format!("note: {UPGRADE_PAGE} didn't open ({error:#}); its progress is asked all the same"))
        }
    }
    let flashing = Instant::now();
    let mut last = None;
    let mut failures = 0;
    loop {
        tokio::time::sleep(timing.progress_every).await;
        if flashing.elapsed() > timing.flash_within {
            return Ok(Flashed::TimedOut(last));
        }
        if !answered && start.0.is_finished() {
            answered = true;
            if !started((&mut start.0).await?, log) {
                *stage = Stage::Uploaded;
                return Ok(Flashed::Stopped);
            }
        }
        let asked = bmc.post(PROGRESS_CGI, progress_body(now()), timing.progress_within).await;
        let read = match asked {
            Ok((status, xml)) if status.is_success() => progress(&xml).map(|percent| (status, percent)),
            Ok((status, _)) => Err(anyhow!("HTTP {status}")),
            Err(error) => Err(error),
        };
        match read {
            Ok((status, percent)) => {
                failures = 0;
                if last != Some(percent) {
                    say(
                        log,
                        format!(
                            "done POST {PROGRESS_CGI} fwtype=0: HTTP {}, the flash at {percent} %, {} s in",
                            status.as_u16(),
                            flashing.elapsed().as_secs()
                        ),
                    );
                }
                last = Some(percent);
                match percent {
                    0..100 => {}
                    100 => return Ok(Flashed::Done),
                    _ => return Ok(Flashed::Refused(percent)),
                }
            }
            Err(error) => {
                failures += 1;
                if failures == 1 {
                    say(log, format!("note: POST {PROGRESS_CGI}: {error:#}"));
                }
                if failures >= timing.progress_failures {
                    return Ok(Flashed::Lost(last));
                }
            }
        }
    }
}

/// Whether the BMC at `url` answers an HTTPS request now, on a new connection: any HTTP answer. Nothing is sent but
/// `GET /`, so any certificate will do ([`tls::any`]).
async fn answers(url: &str, within: Duration) -> bool {
    let client = match reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls::any()))
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(within)
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    client.get(format!("{url}/")).send().await.is_ok()
}

/// How a restart of the BMC ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restart {
    Back,
    /// It answered all along.
    Never,
    /// It stopped answering, and didn't answer again in time.
    Gone,
}

/// The BMC at `url` waited for as it restarts after `what`: gone, unless `gone` already, then back; each wait said.
async fn restarted(url: &str, gone: bool, what: &str, timing: &Timing, log: &Log) -> Restart {
    let ended = Instant::now();
    if !gone {
        loop {
            tokio::time::sleep(timing.away_every).await;
            if !answers(url, timing.answer_within).await {
                say(
                    log,
                    format!(
                        "ok the BMC is restarting: it stopped answering {} s after {what}",
                        ended.elapsed().as_secs()
                    ),
                );
                break;
            }
            if ended.elapsed() > timing.away_within {
                say(
                    log,
                    format!(
                        "NOT OK the BMC still answers {} after {what}: it hasn't restarted",
                        waited(timing.away_within)
                    ),
                );
                return Restart::Never;
            }
        }
    }
    let away = Instant::now();
    loop {
        tokio::time::sleep(timing.back_every).await;
        if answers(url, timing.answer_within).await {
            say(log, format!("ok the BMC answers again, {} s after it stopped", away.elapsed().as_secs()));
            return Restart::Back;
        }
        if away.elapsed() > timing.back_within {
            say(log, format!("NOT OK the BMC didn't come back within {} of going away", waited(timing.back_within)));
            return Restart::Gone;
        }
    }
}

/// `--write`: `image` flashed onto the BMC at `login` as its own web interface does it, for `firmware`, then the
/// result checked; each step into `log`. Whether it was flashed and checks out.
pub async fn write(login: &Login, image: &Path, firmware: &Firmware, timing: &Timing, log: &Log) -> Result<bool> {
    let checked = match checked(image, firmware) {
        Ok(checked) => checked,
        Err(error) => {
            say(log, format!("NOT OK the image is refused: {error:#}"));
            say(log, "Nothing was sent to the BMC");
            return Ok(false);
        }
    };
    checked.said.iter().for_each(|line| say(log, line.as_str()));
    let certificate = certificate(login, log).await;
    if !fresh(login, timing, log).await? {
        return Ok(false);
    }
    let mut bmc = tried(timing, log, "signing in", || Bmc::login(login)).await?;
    say(log, "done POST /cgi/login.cgi: signed in");
    let mut stage = Stage::Nothing;
    let gone = match steps(&mut bmc, &mut stage, &checked, timing, log).await {
        Ok(Flashed::Done) => {
            say(log, "ok the flash is done: its progress read 100 %");
            false
        }
        Ok(Flashed::Refused(percent)) => {
            say(log, format!("NOT OK the BMC gives its flash's progress as {percent}: {REFUSED}"));
            if restarted(&login.url, false, "the failed flash", timing, log).await == Restart::Gone {
                say(log, recovery(firmware));
            }
            return Ok(false);
        }
        Ok(Flashed::Lost(last)) => {
            let at = last.map_or("before any progress".to_string(), |percent| format!("at {percent} %"));
            say(
                log,
                format!(
                    "note: the BMC stopped answering {at}, {} askings in a row: taken for restarting",
                    timing.progress_failures
                ),
            );
            true
        }
        Ok(Flashed::TimedOut(last)) => {
            let at =
                last.map_or("no progress read".to_string(), |percent| format!("its progress last read {percent} %"));
            say(log, format!("NOT OK the flash didn't end within {}: {at}", waited(timing.flash_within)));
            say(log, Stage::Flashing.left());
            say(log, recovery(firmware));
            return Ok(false);
        }
        Ok(Flashed::Stopped) => {
            match bmc.logout(now()).await {
                Ok(()) => say(log, "done GET /cgi/logout.cgi: signed out, as the update's refusals sign out"),
                Err(error) => say(log, format!("note: signing out: {error:#}")),
            }
            say(log, stage.left());
            return Ok(false);
        }
        Err(error) => {
            say(log, format!("NOT OK {error:#}"));
            if stage == Stage::Flashing {
                say(log, stage.left());
                say(log, recovery(firmware));
            } else {
                let _ = bmc.logout(now()).await;
                say(log, stage.left());
            }
            return Ok(false);
        }
    };
    match restarted(&login.url, gone, "the flash's end", timing, log).await {
        Restart::Back => {}
        Restart::Never => {
            say(
                log,
                "Restart it onto the new firmware, Maintenance > Unit Reset in its web interface, then check it: `x10-ikvm-fix flash --image IMAGE`, without --write, reads what it runs",
            );
            return Ok(false);
        }
        Restart::Gone => {
            say(log, recovery(firmware));
            return Ok(false);
        }
    }
    tokio::time::sleep(timing.settle).await;
    verify(login, &checked, certificate.as_deref(), timing, log).await
}

/// The certificate the BMC at `login` serves, in DER, read as the login trusts it, if it is served over HTTPS: none for
/// a stand-in's `http://`, nor if it can't be read, which is said.
async fn certificate(login: &Login, log: &Log) -> Option<Vec<u8>> {
    if !login.url.starts_with("https://") {
        return None;
    }
    match tls::served(&login.url, login.tls.clone()).await {
        Ok(der) => Some(der),
        Err(error) => {
            say(
                log,
                format!(
                    "note: the certificate the BMC serves couldn't be read, so isn't compared after the flash: {error:#}"
                ),
            );
            None
        }
    }
}

/// `attempt` tried up to `timing.verify_tries` times, `timing.verify_every` apart, while it fails: a BMC just back
/// starts its services one by one.
async fn tried<T, F>(timing: &Timing, log: &Log, what: &str, mut attempt: impl FnMut() -> F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt().await {
            Ok(done) => return Ok(done),
            Err(error) if tries < timing.verify_tries => {
                say(log, format!("note: {what}: {error:#}; tried again in {}", waited(timing.verify_every)));
                tokio::time::sleep(timing.verify_every).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// The BMC at `login` checked against `checked`, the image it is to run now: Redfish's version; signed in with the
/// same login; each page the patch changes the image's template filled in, and each script the image's by its SHA-256;
/// the certificate the one served before the flash, `certificate`, if given; signed out. Whether all of it is as it
/// should be, each check said.
pub async fn verify(
    login: &Login,
    checked: &Checked,
    certificate: Option<&[u8]>,
    timing: &Timing,
    log: &Log,
) -> Result<bool> {
    let mut ok = true;
    let mut check = |good: bool, line: String| {
        ok &= good;
        say(log, if good { format!("ok {line}") } else { format!("NOT OK {line}") });
    };
    match tried(timing, log, &format!("GET {MANAGER}"), || bmc::redfish(login, MANAGER)).await {
        Ok(manager) => {
            let version = manager["FirmwareVersion"].as_str().unwrap_or("not given");
            check(version == VERSION, format!("the BMC runs {version} (GET {MANAGER}: HTTP 200)"));
        }
        Err(error) => check(false, format!("the BMC's version: {error:#}")),
    }
    let mut bmc = match tried(timing, log, "signing in", || Bmc::login(login)).await {
        Ok(bmc) => bmc,
        Err(error) => {
            check(false, format!("the BMC doesn't sign in with the login it had: {error:#}"));
            return Ok(false);
        }
    };
    check(true, "the BMC signs in with the login it had: its users kept (POST /cgi/login.cgi)".to_string());
    for (page, template) in &checked.pages {
        match bmc.visit(page).await {
            Ok((status, served)) => {
                let tags = if status.is_success() { served::fills(template, &served) } else { None };
                match tags {
                    Some(tags) => check(
                        true,
                        format!(
                            "{page} is the image's, its {tags} tag(s) filled in (GET /cgi/url_redirect.cgi?url_name={page}: HTTP 200)"
                        ),
                    ),
                    None => check(
                        false,
                        format!(
                            "{page} isn't the image's (GET /cgi/url_redirect.cgi?url_name={page}: HTTP {}, {} bytes)",
                            status.as_u16(),
                            served.len()
                        ),
                    ),
                }
            }
            Err(error) => check(false, format!("{page}: {error:#}")),
        }
    }
    for (path, sha) in &checked.scripts {
        match bmc.fetch(path).await {
            Ok((status, bytes)) => {
                let got = sha256(&bytes);
                if status.is_success() && got == *sha {
                    check(true, format!("{path} is the image's, SHA-256 {sha} (GET {path}: HTTP 200)"));
                } else {
                    check(
                        false,
                        format!(
                            "{path} isn't the image's: GET {path}: HTTP {}, SHA-256 {got}, not {sha}",
                            status.as_u16()
                        ),
                    );
                }
            }
            Err(error) => check(false, format!("{path}: {error:#}")),
        }
    }
    if let Some(before) = certificate {
        match tls::served(&login.url, tls::any()).await {
            Ok(der) => {
                let same = der == before;
                let whose = if same { "the one served before the flash" } else { "another than before the flash" };
                check(same, format!("the certificate it serves is {whose}, SHA-256 {}", tls::fingerprint(&der)));
            }
            Err(error) => check(false, format!("the certificate it serves: {error:#}")),
        }
    }
    match bmc.logout(now()).await {
        Ok(()) => say(log, "done GET /cgi/logout.cgi: signed out"),
        Err(error) => say(log, format!("note: signing out: {error:#}")),
    }
    say(
        log,
        if ok {
            format!("The BMC runs {} now, and checks out", checked.name)
        } else {
            "The BMC doesn't check out: see NOT OK above".to_string()
        },
    );
    Ok(ok)
}
