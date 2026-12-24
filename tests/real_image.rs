//! The real 3.90, Supermicro's zip, which isn't in the repository (it is theirs; download it from them): run by hand,
//! with the zip's path in BMC_FIRMWARE_ZIP,
//!
//!     BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip cargo test --test real_image -- --ignored --nocapture
//!
//! It proves on the real image what the other tests prove on images laid out as it: the zip and image are 3.90's by
//! their SHA-256; every region's CRC-32 and the footer check; the kernel's partitions are the ones testing::PARTITIONS
//! gives; a repack with no change is the same 33,554,432 bytes; each of the five diffs applies to 3.90's file and gives
//! the file the patch names, by both SHA-256s, and so does each of version 0.1.0's; 3.90's own library is changed in its
//! three places and no other, and its lighttpd is replaced by our web server; the key table matches 3.90's own Keymap; the iKVM page, as the BMC serves it filled in, 3.90's own or version 0.1.0's, is patched in flight as the
//! preview patches it, and holds the dialog that the browser can't record the picture where a browser leaves it out;
//! the patched image reads back whole, differs only in the two filesystems' partitions and the index's entries for
//! them, and is the image [`BUILT`] names, byte for byte; and no file of this repository holds a run of the vendor's web
//! filesystem, or of a text of its root filesystem, longer than one line of a diff.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use x10_ikvm_fix::cramfs::Cramfs;
use x10_ikvm_fix::image::{Files, Image};
use x10_ikvm_fix::kernel::Partition;
use x10_ikvm_fix::library::{CODE, CODE_AT, FIRST_ERASE_AT};
use x10_ikvm_fix::live::{Kind, Passed, pass, prepare};
use x10_ikvm_fix::patch::{GAP, X10_390, build, differing, key_table, load, patched_files};
use x10_ikvm_fix::sha256;
use x10_ikvm_fix::testing::{LIBRARY, PARTITIONS, as_served};
use x10_ikvm_fix::webserver::SERVER;

/// The SHA-256 of the image `build` makes from Supermicro's 3.90 with this patch.
const BUILT: &str = "e085ef7caa5d60267e8d06535292c295508b55f289b77a4bb2cc661157f94c8e";

fn image() -> Vec<u8> {
    let path =
        std::env::var("BMC_FIRMWARE_ZIP").expect("BMC_FIRMWARE_ZIP: the path of REDFISH_X10_390_20200717_unsigned.zip");
    let loaded = load(&std::fs::read(&path).expect("reading BMC_FIRMWARE_ZIP"), &X10_390).unwrap();
    assert!(loaded.known, "{:?}", loaded.said);
    loaded.image
}

/// The page with what it holds in its `<template>`, which a browser leaves out of it, and what it holds beside.
fn templated(page: &str) -> (String, String) {
    let (before, rest) = page.split_once("\n<template>\n").expect("a <template>");
    let (held, after) = rest.split_once("\n</template>\n").expect("the <template>'s end");
    assert!(!after.contains("<template>"), "one <template>");
    (held.to_string(), format!("{before}\n{after}"))
}

/// The ids of the dialogs in `html`.
fn dialogs(html: &str) -> Vec<&str> {
    html.split("<div class=\"modal fade\" id=\"").skip(1).filter_map(|rest| rest.split('"').next()).collect()
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn the_real_390_reads_whole_patches_as_the_diffs_say_and_builds_the_image_named() {
    let bytes = image();
    let image = Image::parse(&bytes).unwrap();
    let partitions: Vec<Partition> = PARTITIONS
        .iter()
        .map(|(name, offset, size)| Partition { name: name.to_string(), offset: *offset, size: *size })
        .collect();
    assert_eq!(image.partitions, partitions);
    assert_eq!(
        image.index.get("out_webfs_img.bin").unwrap().text(),
        "[img]: 1700000 71a00a e79c6557 out_webfs_img.bin"
    );

    let (same, _) = image.rebuild(&Files::default()).unwrap();
    assert!(same == bytes, "a repack with no change is the same bytes");

    let patched = patched_files(&image, &X10_390).unwrap();
    for patch in X10_390.patches {
        assert_eq!(sha256(&patched.web[patch.path]), patch.patched, "{}", patch.path);
        for earlier in patch.earlier {
            let (file, diff) = patch.apply_earlier(earlier, &image.web.read(patch.path).unwrap()).unwrap();
            assert_eq!(sha256(&file), earlier.patched, "{} as version {} made it", patch.path, earlier.version);
            let back = diff.reversed().apply(std::str::from_utf8(&file).unwrap()).unwrap();
            assert_eq!(sha256(back.as_bytes()), patch.original, "{} undone", patch.path);
        }
    }
    for change in X10_390.changes {
        let (own, changed) = (image.root.read(change.path).unwrap(), &patched.root[change.path]);
        assert_eq!((sha256(&own), sha256(changed)), (change.original.to_string(), change.changed.to_string()));
        if change.path != LIBRARY {
            assert!(changed == SERVER, "{}: our web server, whole", change.path);
            continue;
        }
        // The code's program header is 3.90's second, 84 bytes in: its length in the file and in memory.
        let places = [100..108, FIRST_ERASE_AT..FIRST_ERASE_AT + 4, CODE_AT..CODE_AT + CODE.len()];
        assert_eq!(own.len(), changed.len(), "nothing moves");
        for range in differing(&own, changed, 1) {
            assert!(places.iter().any(|place| place.start <= range.start && range.end <= place.end), "{range:x?}");
        }
    }
    assert_eq!(
        key_table(&image, &X10_390).unwrap(),
        "each of the table's 106 keys comes out through the BMC's Keymap as its own USB HID usage"
    );

    // The iKVM page as the BMC serves it, its tags filled in, 3.90's own and version 0.1.0's: patched in flight into the
    // patch's, filled in the same, which then passes as it is.
    let prepared = prepare(&image, &X10_390).unwrap();
    let page = prepared.iter().find(|one| matches!(one.kind, Kind::Page { .. })).unwrap();
    let Kind::Page { template, patched, earlier } = &page.kind else { unreachable!() };
    assert!(template.matches("$(").count() > 0, "the template has tags");
    assert_eq!(earlier.iter().map(|one| one.version).collect::<Vec<_>>(), ["0.1.0"]);
    for served in [template, &earlier[0].template] {
        match pass(page, as_served(served).as_bytes()) {
            Passed::Patched { bytes, said } => {
                assert_eq!(String::from_utf8(bytes).unwrap(), as_served(patched));
                println!("{said}");
            }
            Passed::Original { said } => panic!("{said}"),
        }
    }
    assert!(matches!(pass(page, as_served(patched).as_bytes()), Passed::Original { said } if !said.contains("NOT")));
    assert_eq!(patched.matches("<div class=\"container\">").count(), 1, "the Virtual Media dialog's alone");
    assert!(!patched.contains("class=\"jumbotron\""));

    // The one dialog in a <template>, whole; every other still in the page.
    let (held, beside) = templated(patched);
    assert_eq!(dialogs(&held), ["VideoRecordingModal"]);
    assert_eq!(held.matches("<div").count(), held.matches("</div>").count(), "the dialog, whole");
    let mut all = dialogs(template);
    assert!(all.len() > 3, "{all:?}");
    all.retain(|id| *id != "VideoRecordingModal");
    assert_eq!(dialogs(&beside), all);

    let built = build(&bytes, &X10_390).unwrap();
    let after = Image::parse(&built.image).unwrap();
    let areas = x10_ikvm_fix::image::rebuilt_areas(&image, &after).unwrap();
    for range in differing(&bytes, &built.image, GAP) {
        assert!(
            areas.iter().any(|area| area.start <= range.start && range.end <= area.end),
            "{range:?} outside {areas:?}"
        );
    }
    println!("{}", built.report);
    assert_eq!(sha256(&built.image), BUILT, "the image this patch builds from 3.90");
}

/// Every file of the repository at `root`, but its build's output and git's own, by its path from there.
fn tree(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(here) = pending.pop() {
        for entry in std::fs::read_dir(&here).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "target" && name != ".git" {
                    pending.push(path);
                }
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Our web server as built for the BMC, in the repository.
const SERVER_KEPT: &str = "webserver/firmware/lighttpd";

/// How many bytes in a row a run must share with the vendor's files to be found.
const WINDOW: usize = 40;

/// Whether a run shared holds words, 16 letters or digits at least, rather than typography alone: a row of dashes, or
/// spaces and braces, which any two sources share.
fn worded(run: &[u8]) -> bool {
    run.iter().filter(|byte| byte.is_ascii_alphanumeric()).count() >= 16
}

/// Each [`WINDOW`]-byte window of `bytes`, by where it starts, and its Rabin-Karp hash, rolled along.
fn windows(bytes: &[u8]) -> Vec<(usize, u64)> {
    const BASE: u64 = 1_099_511_628_211;
    if bytes.len() < WINDOW {
        return Vec::new();
    }
    let top = (1..WINDOW).fold(1u64, |power, _| power.wrapping_mul(BASE));
    let mut hash =
        bytes[..WINDOW].iter().fold(0u64, |hash, &byte| hash.wrapping_mul(BASE).wrapping_add(u64::from(byte)));
    let mut all = vec![(0, hash)];
    for start in 1..=bytes.len() - WINDOW {
        hash = hash
            .wrapping_sub(u64::from(bytes[start - 1]).wrapping_mul(top))
            .wrapping_mul(BASE)
            .wrapping_add(u64::from(bytes[start + WINDOW - 1]));
        all.push((start, hash));
    }
    all
}

/// For each of `ours`, the longest run of bytes it shares with any of `theirs`, [`WINDOW`] at least: its length, the
/// vendor's file it is in, and the run itself. Every window of ours indexed by its hash, every window of theirs looked
/// up, each hit checked byte for byte and grown both ways.
fn longest_shared(ours: &[(String, Vec<u8>)], theirs: &[(String, Vec<u8>)]) -> Vec<Option<(usize, String, String)>> {
    let mut index: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    for (file, (_, bytes)) in ours.iter().enumerate() {
        for (start, hash) in windows(bytes) {
            // A row of one byte, such as the zeros between a program's parts, is no text, and is there thousands of times.
            if bytes[start..start + WINDOW].iter().any(|&byte| byte != bytes[start]) {
                index.entry(hash).or_default().push((file, start));
            }
        }
    }
    let mut longest: Vec<Option<(usize, String, String)>> = vec![None; ours.len()];
    for (name, bytes) in theirs {
        for (at, hash) in windows(bytes) {
            let Some(hits) = index.get(&hash) else { continue };
            for &(file, start) in hits {
                let mine = &ours[file].1;
                if mine[start..start + WINDOW] != bytes[at..at + WINDOW] {
                    continue;
                }
                let mut back = 0;
                while back < at.min(start) && mine[start - back - 1] == bytes[at - back - 1] {
                    back += 1;
                }
                let mut forward = WINDOW;
                while start + forward < mine.len()
                    && at + forward < bytes.len()
                    && mine[start + forward] == bytes[at + forward]
                {
                    forward += 1;
                }
                let run = &mine[start - back..start + forward];
                if worded(run) && longest[file].as_ref().is_none_or(|(length, _, _)| run.len() > *length) {
                    longest[file] = Some((run.len(), name.clone(), String::from_utf8_lossy(run).into_owned()));
                }
            }
        }
    }
    longest
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn no_file_of_the_repository_holds_more_than_a_line_of_the_vendors_filesystems() {
    let bytes = image();
    let image = Image::parse(&bytes).unwrap();
    let all = |fs: &Cramfs| -> Vec<(String, Vec<u8>)> {
        fs.files().iter().map(|node| (node.path.clone(), fs.read(&node.path).unwrap())).collect()
    };
    // Of the root filesystem the texts, its scripts and settings: its programs share code and words with ours, such as those
    // of the open sources that both are built from.
    let mut root_texts = all(&image.root);
    root_texts.retain(|(_, bytes)| !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok());
    let theirs = [root_texts, all(&image.web)].concat();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // But for the licences of others, which come with their work, and our web server as built, whose sources are here.
    let kept = |path: &PathBuf| {
        !path.ends_with(SERVER_KEPT) && !path.file_name().unwrap().to_string_lossy().starts_with("LICENSE")
    };
    let ours: Vec<(String, Vec<u8>)> = tree(root)
        .into_iter()
        .filter(kept)
        .map(|path| (path.strip_prefix(root).unwrap().display().to_string(), std::fs::read(&path).unwrap()))
        .collect();
    let longest_line = X10_390
        .patches
        .iter()
        .flat_map(|patch| patch.parsed().unwrap().carried().lines().map(str::len).collect::<Vec<_>>())
        .max()
        .unwrap();
    let mut worst = (0, String::new());
    let total: usize = theirs.iter().map(|(_, bytes)| bytes.len()).sum();
    println!("{} files of ours against the vendor's {}, {total} bytes:", ours.len(), theirs.len());
    for ((path, _), shared) in ours.iter().zip(longest_shared(&ours, &theirs)) {
        if let Some((length, from, run)) = shared {
            println!("  {path}: {length} bytes in a row of the vendor's {from}: {run:?}");
            if length > worst.0 {
                worst = (length, format!("{path} and the vendor's {from}"));
            }
        }
    }
    println!(
        "the longest run shared: {} bytes ({}); the longest line of the vendor's a diff carries: {longest_line} bytes",
        worst.0, worst.1
    );
    assert!(worst.0 <= longest_line + 1, "{} bytes in a row of the vendor's: {}", worst.0, worst.1);
}
