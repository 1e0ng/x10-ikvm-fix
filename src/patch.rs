//! The patch for 3.90, and the patched image built from your own copy of Supermicro's: each file the patch changes
//! taken from the image, proven 3.90's own by its SHA-256, changed by its diff in patches/, and the result proven the
//! one the diff was made to give, by its SHA-256 too, so no other firmware is ever patched and no other result ever
//! written; the key table checked against the image's own keymap; the image rebuilt, read back and compared with the
//! original byte range by byte range, every byte outside the two filesystems' partitions and the index's entries for
//! them proven unchanged.
//!
//! The vendor's files are never in this repository: the diffs carry our lines, and around them only the lines of
//! context that say where they go. Of the root filesystem two files change: a library in three places (library.rs), and
//! the web server, replaced whole by our own (webserver.rs).

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::cramfs::Cramfs;
use crate::diff::Diff;
use crate::image::{self, Files, Footer, Image, ROOTFS, WEBFS};
use crate::{keys, library, said, sha256, webserver};

/// A file of the web filesystem the patch changes.
#[derive(Debug, Clone, Copy)]
pub struct Patch {
    /// Its path in the web filesystem, mounted at /web on the BMC.
    pub path: &'static str,
    /// The SHA-256 of the firmware's own file, the one the diff was made against.
    pub original: &'static str,
    /// The change, a unified diff (patches/).
    pub diff: &'static str,
    /// The SHA-256 of the file once changed.
    pub patched: &'static str,
    /// The change as our earlier versions made it, where it was another: a BMC flashed with one of their images serves
    /// the file so, and `preview` patches that too.
    pub earlier: &'static [Earlier],
    /// What it changes, in a line.
    pub what: &'static str,
}

/// A file's change as an earlier version of this tool made it.
#[derive(Debug, Clone, Copy)]
pub struct Earlier {
    /// The version, as its Cargo.toml has it.
    pub version: &'static str,
    /// The change, a unified diff of the same original (patches/, under the version).
    pub diff: &'static str,
    /// The SHA-256 of the file once changed.
    pub patched: &'static str,
}

impl Patch {
    /// The diff, parsed: an error if it isn't one, or is of another path.
    pub fn parsed(&self) -> Result<Diff> {
        self.parse(self.diff)
    }

    fn parse(&self, diff: &str) -> Result<Diff> {
        let diff = Diff::parse(diff).with_context(|| format!("the patch's diff of {}", self.path))?;
        ensure!(format!("/{}", diff.path) == self.path, "the patch for {} carries a diff of {}", self.path, diff.path);
        Ok(diff)
    }

    /// `file`, the firmware's own, changed by the diff: an error unless its SHA-256 is [`Patch::original`], and the
    /// result's [`Patch::patched`].
    pub fn apply(&self, file: &[u8]) -> Result<Vec<u8>> {
        self.changed(file, &self.parsed()?, self.patched)
    }

    /// `file`, the firmware's own, as `earlier`, one of [`Patch::earlier`], changed it, by its SHA-256s too; and the
    /// diff that did.
    pub fn apply_earlier(&self, earlier: &Earlier, file: &[u8]) -> Result<(Vec<u8>, Diff)> {
        let diff = self.parse(earlier.diff)?;
        let changed = self
            .changed(file, &diff, earlier.patched)
            .with_context(|| format!("as version {} did", earlier.version))?;
        Ok((changed, diff))
    }

    fn changed(&self, file: &[u8], diff: &Diff, patched: &str) -> Result<Vec<u8>> {
        let sha = sha256(file);
        ensure!(sha == self.original, "{} has the SHA-256 {sha}, not 3.90's {}", self.path, self.original);
        let text = std::str::from_utf8(file).with_context(|| format!("{} isn't text", self.path))?;
        let changed = diff.apply(text)?.into_bytes();
        let sha = sha256(&changed);
        ensure!(sha == patched, "{} patched has the SHA-256 {sha}, not the patch's {patched}", self.path);
        Ok(changed)
    }
}

/// A file of the root filesystem changed, made from the firmware's own, or replaced.
#[derive(Debug, Clone, Copy)]
pub struct Change {
    /// Its path in the root filesystem, the BMC's /.
    pub path: &'static str,
    /// The SHA-256 of the file it changes, the firmware's own.
    pub original: &'static str,
    /// The SHA-256 of what [`Change::change`] makes of that.
    pub changed: &'static str,
    pub change: fn(&[u8]) -> Result<Vec<u8>>,
    /// What it changes, in a line.
    pub what: &'static str,
}

/// A firmware this crate patches: where it comes from, how to know it, and its patch.
#[derive(Debug, Clone, Copy)]
pub struct Firmware {
    pub name: &'static str,
    /// Supermicro's zip, where they publish it, and its SHA-256.
    pub zip_url: &'static str,
    pub zip_sha256: &'static str,
    /// The image in the zip, and its SHA-256.
    pub bin_name: &'static str,
    pub bin_sha256: &'static str,
    /// The patched image's name, and its report's, as `build` writes them.
    pub out_name: &'static str,
    pub report_name: &'static str,
    /// The web filesystem's keyboard script, whose table the patch adds, and the script with the BMC's keymap.
    pub keyboard: &'static str,
    pub keymap: &'static str,
    pub patches: &'static [Patch],
    pub changes: &'static [Change],
}

/// What a build's report begins with, after the firmware's name: `ATEN's ... (REDFISH_X10_390_20200717), patched by
/// x10-ikvm-fix`.
pub const BUILT_BY: &str = ", patched by x10-ikvm-fix";

/// ATEN's 3.90 for Supermicro's X10 boards, as Supermicro published it on 17 Jul 2020. The image version 0.1.0 of this
/// tool built from it has the SHA-256 ef929299df14369ddfa72100ca52c2f9a6d1b05b39d6c785e4e66894b6a2b5ae.
pub const X10_390: Firmware = Firmware {
    name: "ATEN's BMC firmware 3.90 for Supermicro's X10 boards (REDFISH_X10_390_20200717)",
    zip_url: "https://www.supermicro.com/Bios/softfiles/12115/REDFISH_X10_390_20200717_unsigned.zip",
    zip_sha256: "a825b7f54fceb272e3b708d3d9670d75dc7b378090780030339030c9349d48a7",
    bin_name: "REDFISH_X10_390_20200717_unsigned.bin",
    bin_sha256: "d7be0f7abeb66335f9f0087b032c1b21714094a462d564c5a806de154db20f2d",
    out_name: "REDFISH_X10_390_20200717_ikvm-fix.bin",
    report_name: "REDFISH_X10_390_20200717_ikvm-fix.txt",
    keyboard: "/novnc/include/keyboard.js",
    keymap: "/novnc/include/ast2100.js",
    patches: &[
        Patch {
            path: "/novnc/include/keyboard.js",
            original: "7fd3730c27be4edba0d4b314a9b334eb2acebfa2c1fd5ac6a6a745f0fbc94e52",
            diff: include_str!("../patches/novnc/include/keyboard.js.diff"),
            patched: "2d08270feafe062934155b52ce2d65ed4ef2cea1d2849d447a832b0766851dd3",
            earlier: &[],
            what: "the table from each key's place on the keyboard (KeyboardEvent.code) to the keysym of the US key there, unshifted: usKeysymForCode",
        },
        Patch {
            path: "/novnc/include/input.js",
            original: "5ce1af2c757096d9d338708309244a7f7c2d77b1e862249c2de2d3a7561d283b",
            diff: include_str!("../patches/novnc/include/input.js.diff"),
            patched: "895910c654d51be075b8de6115be250eb095160474bdc928fdfe133ddee8257e",
            earlier: &[Earlier {
                version: "0.1.0",
                diff: include_str!("../patches/0.1.0/novnc/include/input.js.diff"),
                patched: "e259affd66b1acbcadbfa79b5dbcbc0eba25297c3a5c3b86a23f35c06b2ed221",
            }],
            what: "keys the table knows sent by where they are, on keydown and keyup, their keypress swallowed, let go on blur, no modifiers synced from the mouse; the setting kbd_positional 'off' brings back the old way; on a phone, a finger's place worked out from the picture as it is shown",
        },
        Patch {
            path: "/novnc/include/display.js",
            original: "cbcd5ed28a7b059ccc78fa68bcc40f5d19601a4eebe440672a336c2f9fadb1e0",
            diff: include_str!("../patches/novnc/include/display.js.diff"),
            patched: "86110e5c21d6b127e3905a299925c7384e5aace7b7e61613f7fc7114927614cf",
            earlier: &[Earlier {
                version: "0.1.0",
                diff: include_str!("../patches/0.1.0/novnc/include/display.js.diff"),
                patched: "3abf7a85f8d7736ac91ab8d5f972339e55fecbdee1a46bec84053ebaafd77ea3",
            }],
            what: "the picture kept at the scale chosen when the server's resolution changes, not reset to 100 %; on a phone, the whole of it fitted to the window",
        },
        Patch {
            path: "/page/man_ikvm_html5_bootstrap.www",
            original: "c201b9fffd4f5dc5c17ebae372b4a3b642a9579f2d0171e3dd1e4c569d3e7179",
            diff: include_str!("../patches/page/man_ikvm_html5_bootstrap.www.diff"),
            patched: "0fe08c75d9532c4f7a73604d3ec9e8b7ab83e0ab999cc89191fab27455816845",
            earlier: &[Earlier {
                version: "0.1.0",
                diff: include_str!("../patches/0.1.0/page/man_ikvm_html5_bootstrap.www.diff"),
                patched: "773e89f300f200421b673e071f0240095b5604918f1b25eecefce7c157eadd47",
            }],
            what: "the iKVM/HTML5 page without Bootstrap's fixed-width container and jumbotron, so the picture starts at the window's left edge; on a phone, the picture over the whole window, with buttons beside it for the menu and the virtual keyboard; and no dialog at each load that the browser can't record the picture",
        },
        Patch {
            path: "/page/main_fw_upgrade.www",
            original: "1ef0f57e837ba177a44e74d4a32eca55daa6cf28a95d40e3a53666c5b0216e1a",
            diff: include_str!("../patches/page/main_fw_upgrade.www.diff"),
            patched: "820e078c7d2a3938f9491160d29a1d09064cef4c02479972f59468e5a088aa64",
            earlier: &[],
            what: "the update's progress page saying so when nothing was written, which 3.90's calls 100 %",
        },
    ],
    changes: &[
        Change {
            path: "/lib/libipmi.so",
            original: "d569f6846d9668178a3ebdc9fd5ba09c740cc9dd119b210a134f15673653cee8",
            changed: "8853ea56013f8c7af619bc851fa8cf6088bbec641c9c56cb3c60e90e994f002a",
            change: library::held,
            what: "every update holding the running system in memory before it erases the flash the system runs from, or erasing nothing: process_image, hold/",
        },
        Change {
            path: "/usr/local/httpd/sbin/lighttpd",
            original: "3afcb715100717ffad37f8baead374a5f0c3249194aca5ea18144dbd0da94615",
            changed: "886dde41b3f155ef29452c3350bdc24ded484027163b5a7e96e7e5a47f002db1",
            change: webserver::ours,
            what: "our own web server in place of lighttpd 1.4.32: TLS 1.3 alone, and an uploaded firmware handed on as it comes, not kept whole in the BMC's memory first, webserver/",
        },
    ],
};

/// What a file given was, and the image in it.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub image: Vec<u8>,
    /// Whether it is `firmware`'s, its zip's and image's SHA-256 both as published.
    pub known: bool,
    pub said: Vec<String>,
}

/// `bytes`, Supermicro's zip or the image in it, and whether it is `firmware`'s by its SHA-256. A zip's image is its one
/// entry ending .bin, checked against its CRC-32.
pub fn load(bytes: &[u8], firmware: &Firmware) -> Result<Loaded> {
    let mut said = Vec::new();
    let mut known = true;
    let image = if bytes.starts_with(b"PK\x03\x04") {
        let zip_sha256 = sha256(bytes);
        if zip_sha256 == firmware.zip_sha256 {
            said.push(format!(
                "ok the zip is {}'s, SHA-256 {zip_sha256}, as published at {}",
                firmware.name, firmware.zip_url
            ));
        } else {
            known = false;
            said.push(format!(
                "NOT OK the zip's SHA-256 is {zip_sha256}, not {}, that of {}",
                firmware.zip_sha256, firmware.zip_url
            ));
        }
        let entries = crate::zip::entries(bytes)?;
        let bins: Vec<&str> =
            entries.iter().map(|entry| entry.name.as_str()).filter(|name| name.ends_with(".bin")).collect();
        let [bin] = bins[..] else {
            bail!("the zip holds {} images (.bin), not one: {bins:?}", bins.len());
        };
        said.push(format!("the image in it: {bin}"));
        crate::zip::read(bytes, bin)?
    } else {
        bytes.to_vec()
    };
    let bin_sha256 = sha256(&image);
    if bin_sha256 == firmware.bin_sha256 {
        said.push(format!("ok the image is {}, {} bytes, SHA-256 {bin_sha256}", firmware.bin_name, image.len()));
    } else {
        known = false;
        said.push(format!(
            "NOT OK the image's SHA-256 is {bin_sha256}, not {}'s {}: the patch is for that image alone",
            firmware.bin_name, firmware.bin_sha256
        ));
    }
    Ok(Loaded { image, known, said })
}

/// The patch's own check of `image`: each file it changes is `firmware`'s original, by its SHA-256. Each said; an
/// error if any isn't.
pub fn originals(image: &Image, firmware: &Firmware) -> Result<Vec<String>> {
    let mut said = Vec::new();
    let mut wrong = Vec::new();
    let web = firmware.patches.iter().map(|patch| (&image.web, patch.path, patch.original));
    let root = firmware.changes.iter().map(|change| (&image.root, change.path, change.original));
    for (fs, path, original) in web.chain(root) {
        let sha = sha256(&fs.read(path)?);
        if sha == original {
            said.push(format!("ok {path} is 3.90's, SHA-256 {sha}"));
        } else {
            wrong.push(format!("{path} has the SHA-256 {sha}, not 3.90's {original}"));
        }
    }
    if !wrong.is_empty() {
        bail!("not the firmware this patch is for: {}", wrong.join("; "));
    }
    Ok(said)
}

/// Each file the patch changes, of both filesystems, by its path, as the patch makes it from `image`'s own: an error
/// unless each is `firmware`'s original and comes out as the patch's, by both SHA-256s ([`Patch::apply`], [`Change`]).
pub fn patched_files(image: &Image, firmware: &Firmware) -> Result<Files> {
    let web = |patch: &Patch| Ok((patch.path.to_string(), patch.apply(&image.web.read(patch.path)?)?));
    let root = |change: &Change| {
        let own = image.root.read(change.path)?;
        let sha = sha256(&own);
        ensure!(sha == change.original, "{} has the SHA-256 {sha}, not 3.90's {}", change.path, change.original);
        let file = (change.change)(&own).with_context(|| format!("changing {}", change.path))?;
        let sha = sha256(&file);
        ensure!(sha == change.changed, "{} comes out with the SHA-256 {sha}, not {}", change.path, change.changed);
        Ok((change.path.to_string(), file))
    };
    Ok(Files {
        root: firmware.changes.iter().map(root).collect::<Result<_>>()?,
        web: firmware.patches.iter().map(web).collect::<Result<_>>()?,
    })
}

/// The key table the patch adds to the keyboard script, read from its diff's added lines, checked against the keymap of
/// `image`'s own ast2100.js.
pub fn key_table(image: &Image, firmware: &Firmware) -> Result<String> {
    let keyboard = firmware
        .patches
        .iter()
        .find(|patch| patch.path == firmware.keyboard)
        .ok_or_else(|| anyhow!("the patch has no {}", firmware.keyboard))?;
    let table = keys::table(&keyboard.parsed()?.added())?;
    let keymap =
        keys::keymap(&String::from_utf8(image.web.read(firmware.keymap)?).context("the image's keymap script")?)?;
    keys::check(&table, &keymap)
}

/// `a` and `b`'s differing bytes, as ranges, those fewer than `gap` bytes apart joined: every byte outside them is the
/// same in both. Both the same length.
pub fn differing(a: &[u8], b: &[u8], gap: usize) -> Vec<Range<usize>> {
    assert_eq!(a.len(), b.len(), "differing compares bytes of the same length");
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    while at < a.len() {
        // Equal pages are skipped whole.
        let page = (at + 4096).min(a.len());
        if a[at..page] == b[at..page] {
            at = page;
            continue;
        }
        if a[at] != b[at] {
            let start = at;
            while at < a.len() && a[at] != b[at] {
                at += 1;
            }
            match ranges.last_mut() {
                Some(last) if start - last.end < gap => last.end = at,
                _ => ranges.push(start..at),
            }
        } else {
            at += 1;
        }
    }
    ranges
}

/// How close two differing ranges may be and still be said apart.
pub const GAP: usize = 64;

/// The patched image, and its report.
#[derive(Debug, Clone)]
pub struct Built {
    pub image: Vec<u8>,
    /// Every step, the layout, the files changed, each byte range that differs, and the proof that nothing else does.
    pub report: String,
    /// The report's last lines, for a terminal.
    pub summary: String,
}

/// `original`, `firmware`'s image, patched. In turn: the image read and checked throughout ([`Image::parse`]); a
/// repack with no change proven the same bytes; each file the patch changes proven the firmware's own, and changed into
/// the patch's, by both SHA-256s; the key table checked against the image's keymap; the image rebuilt with the patched
/// files, read and checked throughout again, each patched file read back as written, each other file's compressed blocks
/// the original's bytes; and the two compared, every byte outside the two filesystems' partitions and the index's
/// entries for them proven unchanged. An error at any step, and no image.
pub fn build(original: &[u8], firmware: &Firmware) -> Result<Built> {
    let mut report = format!("{}{BUILT_BY} {}\n\n", firmware.name, env!("CARGO_PKG_VERSION"));
    let image = Image::parse(original).context("the original image")?;
    report.push_str(&format!(
        "The original: {}, {} bytes, SHA-256 {}\n",
        firmware.bin_name,
        original.len(),
        sha256(original)
    ));
    report.push_str(&format!("from the zip published at {}, SHA-256 {}\n\n", firmware.zip_url, firmware.zip_sha256));
    report.push_str(
        "Its layout, every image's CRC-32 checked, the partitions as its kernel's own MTD table gives them:\n",
    );
    for line in image.map() {
        report.push_str(&format!("  {line}\n"));
    }
    report.push_str(&format!(
        "  the footer: ATENs_FW, version {}.{:02x}, root filesystem {}, web filesystem {}\n\n",
        image.footer.major,
        image.footer.minor,
        Footer::said(&image.footer.rootfs),
        Footer::said(&image.footer.webfs)
    ));

    let (same, _) = image.rebuild(&Files::default())?;
    if same != original {
        let first = differing(original, &same, 1);
        bail!(
            "a repack with no change isn't the same bytes: it differs at {}",
            first.iter().map(said).collect::<Vec<_>>().join(", ")
        );
    }
    report.push_str(&format!("A repack with no change: the same {} bytes, SHA-256 {}.\n\n", same.len(), sha256(&same)));

    for line in originals(&image, firmware)? {
        report.push_str(&format!("{line}\n"));
    }
    report.push_str(&format!("ok {}\n\n", key_table(&image, firmware)?));

    let files = patched_files(&image, firmware)?;
    let (rebuilt, levels) = image.rebuild(&files)?;
    let after = Image::parse(&rebuilt).context("the patched image, read back")?;
    let web = firmware.patches.iter().map(|patch| (patch.path, patch.what)).collect::<Vec<_>>();
    let root = firmware.changes.iter().map(|change| (change.path, change.what)).collect::<Vec<_>>();
    let filesystems = [
        ("web", "/web", &image.web, &after.web, &files.web, levels.web, web),
        ("root", "/", &image.root, &after.root, &files.root, levels.root, root),
    ];
    for (name, mounted, before, after, files, level, whats) in filesystems.into_iter().filter(|fs| !fs.4.is_empty()) {
        report.push_str(&format!("The files changed in the {name} filesystem, {mounted} on the BMC, each 4 KiB page compressed alone with zlib at level {level}:\n"));
        for (path, what) in whats {
            let (was, read) = (before.read(path)?, after.read(path)?);
            ensure!(read == files[path], "{path} reads back from the patched image other than written");
            report.push_str(&format!(
                "  {path}: {} bytes, SHA-256 {} -> {} bytes, SHA-256 {}: {what}\n",
                was.len(),
                sha256(&was),
                read.len(),
                sha256(&read)
            ));
        }
        report.push_str(&format!(
            "The {name} filesystem: {:#x} bytes -> {:#x}, its blocks {} -> {}, its CRC-32 {:08x} -> {:08x}; its other {} files' and links' compressed blocks byte for byte 3.90's, read back.\n",
            before.bytes.len(),
            after.bytes.len(),
            before.blocks,
            after.blocks,
            before.crc,
            after.crc,
            kept_blocks(before, after, files)?
        ));
    }
    report.push_str(&format!(
        "The footer: at {:#x} -> {:#x}, its root filesystem's {} -> {}, its web filesystem's {} -> {}.\n",
        image.footer_at,
        after.footer_at,
        Footer::said(&image.footer.rootfs),
        Footer::said(&after.footer.rootfs),
        Footer::said(&image.footer.webfs),
        Footer::said(&after.footer.webfs)
    ));
    for name in [ROOTFS, WEBFS] {
        report.push_str(&format!(
            "The index's entry: \"{}\" -> \"{}\".\n",
            image.index.get(name)?.text(),
            after.index.get(name)?.text()
        ));
    }
    report.push('\n');

    let areas = image::rebuilt_areas(&image, &after)?;
    let ranges = differing(original, &rebuilt, GAP);
    report.push_str(&format!(
        "The byte ranges that differ from the original, ends exclusive, those under {GAP} bytes apart joined: every byte outside them is the original's.\n"
    ));
    let mut outside = Vec::new();
    for range in &ranges {
        let area = match areas.iter().position(|area| area.start <= range.start && range.end <= area.end) {
            Some(0) => "the root filesystem's partition",
            Some(1) => "the web filesystem's partition",
            Some(_) => "the index, from its entry for out_rootfs_img.bin",
            None => {
                outside.push(said(range));
                "OUTSIDE the areas the patch may change"
            }
        };
        report.push_str(&format!("  {} ({} bytes): {area}\n", said(range), range.len()));
    }
    ensure!(
        outside.is_empty(),
        "the patched image differs outside the two filesystems' partitions and their index entries: {}",
        outside.join(", ")
    );

    report.push_str(&format!(
        "\nNo byte differs outside {} (the root filesystem's partition), {} (the web filesystem's, its cramfs and ATEN's footer) and {} (the index from its entry for out_rootfs_img.bin): each stretch outside them, the same in both:\n",
        said(&areas[0]),
        said(&areas[1]),
        said(&areas[2])
    ));
    for stretch in outside_of(&areas, original.len()) {
        ensure!(
            original[stretch.clone()] == rebuilt[stretch.clone()],
            "the patched image differs in {}",
            said(&stretch)
        );
        report.push_str(&format!(
            "  {} ({} bytes): SHA-256 {}\n",
            said(&stretch),
            stretch.len(),
            sha256(&original[stretch.clone()])
        ));
    }
    let summary = format!(
        "ok the patched image: {} bytes, SHA-256 {}; {} byte range(s) differ, all inside {}, {} and {}\n",
        rebuilt.len(),
        sha256(&rebuilt),
        ranges.len(),
        said(&areas[0]),
        said(&areas[1]),
        said(&areas[2])
    );
    report.push_str(&format!("\n{summary}"));
    Ok(Built { image: rebuilt, report, summary })
}

/// The stretches of `0..length` outside `areas`, in order.
pub fn outside_of(areas: &[Range<usize>], length: usize) -> Vec<Range<usize>> {
    let mut sorted = areas.to_vec();
    sorted.sort_by_key(|area| area.start);
    let mut stretches = Vec::new();
    let mut at = 0;
    for area in sorted {
        if area.start > at {
            stretches.push(at..area.start);
        }
        at = at.max(area.end);
    }
    if at < length {
        stretches.push(at..length);
    }
    stretches
}

/// How many files and links of `before` kept their compressed blocks, byte for byte, in `after`: every one but those in
/// `replaced`. An error for one that didn't.
fn kept_blocks(before: &Cramfs, after: &Cramfs, replaced: &BTreeMap<String, Vec<u8>>) -> Result<usize> {
    let mut kept = 0;
    for (number, chunk) in before.chunks.iter().enumerate() {
        let path = &before.nodes[chunk.nodes[0]].path;
        if replaced.contains_key(path) {
            continue;
        }
        let moved = after.chunk_of(after.find(path)?).ok_or_else(|| anyhow!("{path} lost its data"))?;
        let blocks: Vec<&[u8]> = chunk.blocks().into_iter().map(|block| &before.bytes[block]).collect();
        let now: Vec<&[u8]> = after.chunks[moved].blocks().into_iter().map(|block| &after.bytes[block]).collect();
        ensure!(blocks == now, "{path}'s compressed blocks changed (chunk {number})");
        kept += chunk.nodes.len();
    }
    Ok(kept)
}
