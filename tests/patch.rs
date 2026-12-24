//! The patch (src/patch.rs) on an image laid out as 3.90's, its firmware known by SHA-256 as 3.90's is
//! (src/testing.rs): loaded from its zip or alone, refused if it isn't the firmware's own, patched by its diffs, and
//! compared with the original byte range by byte range; what the BMC serves against the image's files
//! (src/served.rs); 3.90's own five diffs, and version 0.1.0's, which carry our lines and only a few of the vendor's,
//! for context; and the stand-ins those diffs apply to, with none of the vendor's lines but these (src/testing.rs).

use x10_ikvm_fix::diff::{Diff, Hunk, Line};
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::patch::{Change, Firmware, X10_390, build, differing, load, outside_of, patched_files};
use x10_ikvm_fix::served::{self, Verdict};
use x10_ikvm_fix::webserver::SERVER;
use x10_ikvm_fix::{sha256, testing};

fn setup() -> (Vec<u8>, Vec<u8>, Firmware) {
    let bin = testing::web_image();
    let zip = testing::zip("TEST.bin", &bin);
    let firmware = testing::firmware(&bin, &zip);
    (bin, zip, firmware)
}

#[test]
fn the_firmware_is_known_by_its_zips_and_its_images_sha256() {
    let (bin, zip, firmware) = setup();
    let loaded = load(&zip, &firmware).unwrap();
    assert!(loaded.known && loaded.image == bin);
    assert!(
        loaded.said[0].starts_with("ok the zip is a test firmware laid out as 3.90's, SHA-256 "),
        "{:?}",
        loaded.said
    );
    assert_eq!(loaded.said[1], "the image in it: TEST.bin");
    assert!(load(&bin, &firmware).unwrap().known, "the image alone");

    let other = testing::zip("TEST.bin", &bin[..bin.len() - 1]);
    let loaded = load(&other, &firmware).unwrap();
    assert!(!loaded.known);
    assert!(loaded.said[0].starts_with("NOT OK the zip's SHA-256 is "));
    assert!(loaded.said[2].starts_with("NOT OK the image's SHA-256 is "));
}

#[test]
fn the_patched_image_differs_only_in_its_filesystems_and_their_index_entries_and_its_report_proves_it() {
    let (bin, _, firmware) = setup();
    let built = build(&bin, &firmware).unwrap();
    let after = Image::parse(&built.image).unwrap();
    for patch in firmware.patches {
        assert_eq!(sha256(&after.web.read(patch.path).unwrap()), patch.patched, "{}", patch.path);
    }
    assert_eq!(after.web.read("/novnc/include/keyboard.js").unwrap(), testing::keyboard_patched().into_bytes());
    assert_eq!(after.web.read("/page/man_ikvm_html5_bootstrap.www").unwrap(), testing::PAGE_PATCHED.as_bytes());
    assert_eq!(after.web.read("/js/one.js").unwrap(), b"var same = 1;\n");
    let library = after.root.read(testing::LIBRARY).unwrap();
    assert_eq!(library, x10_ikvm_fix::library::held(&testing::library()).unwrap());
    assert_eq!(after.root.read("/etc/version").unwrap(), b"3.90\n");
    let report = &built.report;
    assert!(report.starts_with("a test firmware laid out as 3.90, patched by x10-ikvm-fix "), "{report}");
    assert!(report.contains("A repack with no change: the same 33554432 bytes, SHA-256 "), "{report}");
    assert!(
        report.contains("ok each of the table's 106 keys comes out through the BMC's Keymap as its own USB HID usage")
    );
    assert!(report.contains(&format!("/novnc/include/keyboard.js: {} bytes, SHA-256 ", testing::KEYBOARD.len())));
    assert!(report.contains("compressed blocks byte for byte 3.90's, read back."));
    assert!(!report.contains("OUTSIDE"));
    assert!(report.contains("/lib/libipmi.so: 1224704 bytes, SHA-256 "), "{report}");
    assert!(report.contains("No byte differs outside 0x0400000-0x1400000 (the root filesystem's partition), 0x1700000-0x1f40000 (the web filesystem's, its cramfs and ATEN's footer) and 0x1fc00"));
    assert!(report.contains("  0x0000000-0x0400000 (4194304 bytes): SHA-256 "));
    assert!(report.contains("  0x1400000-0x1700000 (3145728 bytes): SHA-256 "));
    assert!(built.summary.starts_with("ok the patched image: 33554432 bytes, SHA-256 "));
    assert_eq!(&built.image[..0x40_0000], &bin[..0x40_0000]);
    assert_eq!(&built.image[0x140_0000..0x170_0000], &bin[0x140_0000..0x170_0000]);
    assert_eq!(&built.image[0x1F4_0000..0x1FC_0000], &bin[0x1F4_0000..0x1FC_0000]);
}

#[test]
fn an_image_whose_files_arent_the_firmwares_own_is_refused() {
    let (bin, _, mut firmware) = setup();
    let mut patches = firmware.patches.to_vec();
    patches[0].original = "0000000000000000000000000000000000000000000000000000000000000000";
    firmware.patches = Box::leak(patches.into_boxed_slice());
    let error = build(&bin, &firmware).unwrap_err().to_string();
    assert!(
        error.starts_with("not the firmware this patch is for: /novnc/include/keyboard.js has the SHA-256 "),
        "{error}"
    );
}

/// The library, the one file of the root filesystem that changes, is known before and after as each page is.
#[test]
fn a_library_that_isnt_the_firmwares_own_or_comes_out_otherwise_builds_nothing() {
    let (bin, _, known) = setup();
    let with = |change: fn(&mut Change)| {
        let mut changes = known.changes.to_vec();
        change(&mut changes[0]);
        Firmware { changes: Box::leak(changes.into_boxed_slice()), ..known }
    };
    const ANOTHER: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let error = build(&bin, &with(|change| change.original = ANOTHER)).unwrap_err().to_string();
    assert!(error.starts_with("not the firmware this patch is for: /lib/libipmi.so has the SHA-256 "), "{error}");
    let error = build(&bin, &with(|change| change.changed = ANOTHER)).unwrap_err().to_string();
    assert!(error.starts_with("/lib/libipmi.so comes out with the SHA-256 "), "{error}");
    let error = format!(
        "{:#}",
        build(&bin, &with(|change| change.change = |_| anyhow::bail!("laid out otherwise"))).unwrap_err()
    );
    assert_eq!(error, "changing /lib/libipmi.so: laid out otherwise");
}

#[test]
fn a_diff_that_doesnt_apply_to_the_images_file_builds_nothing() {
    let (bin, _, mut firmware) = setup();
    let mut patches = firmware.patches.to_vec();
    // The page's diff moved down a line: its context no longer where the file has it.
    patches[1].diff = Box::leak(testing::PAGE_DIFF.replace("@@ -1,3 +1,3 @@", "@@ -2,3 +2,3 @@").into_boxed_str());
    firmware.patches = Box::leak(patches.into_boxed_slice());
    let error = format!("{:#}", build(&bin, &firmware).unwrap_err());
    assert!(error.contains("line 2 isn't what the hunk -2,3 +2,3 has there"), "{error}");
    let error = format!("{:#}", patched_files(&Image::parse(&bin).unwrap(), &firmware).unwrap_err());
    assert!(error.contains("this isn't the file the diff was made against"), "{error}");
}

#[test]
fn a_diff_that_gives_another_file_than_the_patchs_builds_nothing() {
    let (bin, _, mut firmware) = setup();
    let mut patches = firmware.patches.to_vec();
    patches[1].patched = "1111111111111111111111111111111111111111111111111111111111111111";
    firmware.patches = Box::leak(patches.into_boxed_slice());
    let error = format!("{:#}", build(&bin, &firmware).unwrap_err());
    assert!(error.starts_with("/page/man_ikvm_html5_bootstrap.www patched has the SHA-256 "), "{error}");
    assert!(
        error.ends_with("not the patch's 1111111111111111111111111111111111111111111111111111111111111111"),
        "{error}"
    );
}

/// The patch's diff of 3.90's file at `path`.
fn diff(path: &str) -> Diff {
    X10_390.patches.iter().find(|patch| patch.path == path).unwrap().parsed().unwrap()
}

#[test]
fn the_dialog_that_the_browser_cant_record_the_picture_goes_between_two_lines_of_ours_not_through_the_diff() {
    let page = diff("/page/man_ikvm_html5_bootstrap.www");
    let [.., open, close] = &page.hunks[..] else { panic!("{} hunks", page.hunks.len()) };
    // The vendor's lines the two hunks carry: the comments before the dialog and after it, and none of the dialog.
    let carried = |hunk: &Hunk| -> Vec<Line> {
        hunk.lines.iter().filter(|line| !matches!(line, Line::Added(_))).cloned().collect()
    };
    let context = |text: &str| Line::Context(text.into());
    assert_eq!(carried(open), [context(""), context("<!-- Warning Modal of Video Recording -->")]);
    assert_eq!(carried(close), [context("<!-- End of Warning Modal of Video Recording -->"), context("")]);
    assert_eq!(open.lines[open.lines.len() - 2..], [Line::Added("<template>".into()), carried(open)[1].clone()]);
    assert_eq!(close.lines[..2], [carried(close)[0].clone(), Line::Added("</template>".into())]);
    for word in ["VideoRecordingModal", "modal"] {
        assert!(!page.carried().contains(word), "the diff carries the dialog's {word}");
    }
}

#[test]
fn version_0_1_0_is_known_by_its_own_diffs_of_the_same_files() {
    let changed: Vec<&str> =
        X10_390.patches.iter().filter(|patch| !patch.earlier.is_empty()).map(|patch| patch.path).collect();
    assert_eq!(
        changed,
        ["/novnc/include/input.js", "/novnc/include/display.js", "/page/man_ikvm_html5_bootstrap.www"],
        "keyboard.js is as it was"
    );
    for patch in X10_390.patches {
        for earlier in patch.earlier {
            assert_eq!(earlier.version, "0.1.0");
            assert_eq!(format!("/{}", Diff::parse(earlier.diff).unwrap().path), patch.path);
            assert_eq!(earlier.patched.len(), 64);
            assert!(earlier.patched != patch.patched && earlier.patched != patch.original, "{}", patch.path);
        }
    }
}

#[test]
fn a_stand_in_has_the_diffs_lines_at_their_numbers_and_ours_around_them() {
    let diff =
        Diff::parse("--- a/x\n+++ b/x\n@@ -3,3 +3,3 @@\n three\n-four\n+FOUR\n five\n@@ -8 +8,2 @@\n eight\n+more\n");
    let diffs = [diff.unwrap()];
    let file = testing::stand_in(&diffs, "ours\n@@ here\nmore of ours\n@@ and here\nthe last of ours\n");
    assert_eq!(file, "ours\n\nthree\nfour\nfive\nmore of ours\n\neight\nthe last of ours\n");
    let patched = diffs[0].apply(&file).unwrap();
    assert_eq!(patched, "ours\n\nthree\nFOUR\nfive\nmore of ours\n\neight\nmore\nthe last of ours\n");
}

#[test]
#[should_panic(expected = "the scaffold's piece before line 3 is 1 too long")]
fn a_scaffold_that_doesnt_fit_between_the_diffs_lines_is_refused() {
    let diff = Diff::parse("--- a/x\n+++ b/x\n@@ -3 +3,2 @@\n three\n+more\n").unwrap();
    testing::stand_in(&[diff], "one\ntwo\nthree\n@@ here\nthe last\n");
}

#[test]
fn the_390_patch_is_five_diffs_a_changed_library_and_our_web_server_each_file_known_before_and_after_by_its_sha256() {
    assert_eq!(X10_390.patches.len(), 5);
    let [library, server] = X10_390.changes else { panic!("{} changes", X10_390.changes.len()) };
    assert_eq!((library.path, server.path), (testing::LIBRARY, "/usr/local/httpd/sbin/lighttpd"));
    // Our web server as webserver/ keeps it: after a change there, its new SHA-256 is the one this says.
    assert_eq!(sha256(SERVER), server.changed);
    // A 32-bit ELF program for ARM.
    assert_eq!((&SERVER[..6], &SERVER[16..20]), (&b"\x7fELF\x01\x01"[..], &[2, 0, 40, 0][..]));
    let shas = X10_390.patches.iter().map(|patch| (patch.path, patch.original, patch.patched));
    let changes = X10_390.changes.iter().map(|change| (change.path, change.original, change.changed));
    for (path, original, patched) in shas.chain(changes) {
        for sha in [original, patched] {
            assert!(
                sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
                "{path}"
            );
        }
        assert_ne!(original, patched);
    }
    for patch in X10_390.patches {
        let diff = patch.parsed().unwrap();
        assert_eq!(format!("/{}", diff.path), patch.path);
    }
    let page = diff("/page/man_ikvm_html5_bootstrap.www");
    assert_eq!(
        page.carried().lines().filter(|line| line.contains("class=")).collect::<Vec<_>>(),
        ["    <div class=\"container\">", "      <div class=\"jumbotron\">"]
    );
    assert!(
        !page.added().contains("class="),
        "the console's container and jumbotron gone; the Virtual Media dialog's container, which the diff doesn't touch, stays"
    );
    let progress = diff("/page/main_fw_upgrade.www");
    assert!(progress.added().contains("else if (percent_complete > 100) {"), "{}", progress.added());
    assert!(progress.added().contains("stopPoll ();"), "the page stops asking, as it does at 100");
    let display = diff("/novnc/include/display.js").added();
    assert!(display.contains("canvas.style.width = Math.round(this._scale * width) + 'px';"));
    assert!(display.contains("canvas.style.height = Math.round(this._scale * height) + 'px';"));
    assert!(display.contains("Display.fit = function (width, height, windowWidth, windowHeight, toolbar) {"));
    let input = diff("/novnc/include/input.js").added();
    assert!(input.contains("'positional': WebUtil.readSetting('kbd_positional', 'on') !== 'off'"));
    assert!(input.contains("['positional', 'rw', 'bool']"));
    assert!(input.contains("Display.pixel(x, y, box.width, box.height, canvas.width, canvas.height)"));
    let keyboard = diff("/novnc/include/keyboard.js").added();
    assert!(keyboard.contains("usKeysymForCode : usKeysymForCode,"));
}

/// The longest run of the vendor's lines in a row in `diff`, its context and removed lines between two of ours.
fn longest_carried_run(diff: &Diff) -> usize {
    let mut longest = 0;
    for hunk in &diff.hunks {
        let mut run = 0;
        for line in &hunk.lines {
            run = if matches!(line, Line::Added(_)) { 0 } else { run + 1 };
            longest = longest.max(run);
        }
    }
    longest
}

#[test]
fn the_diffs_carry_only_a_few_of_the_vendors_lines_for_context() {
    let mut carried = 0;
    let mut added = 0;
    for patch in X10_390.patches {
        let earlier = patch.earlier.iter().map(|earlier| Diff::parse(earlier.diff).unwrap());
        for diff in std::iter::once(patch.parsed().unwrap()).chain(earlier) {
            let run = longest_carried_run(&diff);
            assert!(run <= 3, "{}: {run} of the vendor's lines in a row", patch.path);
        }
        let diff = patch.parsed().unwrap();
        carried += diff.carried().len();
        added += diff.added().len();
    }
    assert!(carried < 2_400, "the diffs carry {carried} bytes of the vendor's text");
    assert!(added > 12_000, "and {added} of ours");
}

#[test]
fn differing_ranges_join_when_close_and_cover_every_differing_byte() {
    let a = vec![0u8; 10_000];
    let mut b = a.clone();
    for at in [5, 6, 7, 40, 200, 9_999] {
        b[at] = 1;
    }
    assert_eq!(differing(&a, &b, 64), [5..41, 200..201, 9_999..10_000]);
    assert_eq!(differing(&a, &b, 1), [5..8, 40..41, 200..201, 9_999..10_000]);
    assert!(differing(&a, &a, 64).is_empty());
    assert_eq!(outside_of(&[100..200, 10..20], 300), [0..10, 20..100, 200..300]);
}

#[test]
fn what_the_bmc_serves_is_the_images_file_or_its_page_with_its_tags_filled_in() {
    let (bin, _, _) = setup();
    let image = Image::parse(&bin).unwrap();
    let page = testing::PAGE.replace("$(SID)", "dGVzdC1zZXNzaW9uLTAx").replace(
        "</body>",
        "<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"YW5vdGhlci10ZXN0LWNzcmYtdG9rZW4tMDEyMzQ1Njc4OQ\");</script></body>",
    );
    let served = vec![
        ("novnc/include/keyboard.js".to_string(), testing::KEYBOARD.as_bytes().to_vec()),
        ("css/bootstrap.css".to_string(), b".container { width: 970px; }\n".to_vec()),
        ("man_ikvm_html5_bootstrap.html".to_string(), page.into_bytes()),
        ("long.html".to_string(), b"<p>another page</p>\n".to_vec()),
        ("login.cgi.html".to_string(), b"<html>ok</html>".to_vec()),
    ];
    let compared = served::compare(&image.web, &served).unwrap();
    let verdicts: Vec<&Verdict> = compared.iter().map(|compared| &compared.verdict).collect();
    assert_eq!(
        verdicts,
        [&Verdict::Same, &Verdict::Differs, &Verdict::Filled(1), &Verdict::Differs, &Verdict::NotInImage]
    );
    assert_eq!(
        compared[0].said(),
        "ok novnc/include/keyboard.js is the image's /novnc/include/keyboard.js, byte for byte"
    );
    assert_eq!(
        compared[2].said(),
        "ok man_ikvm_html5_bootstrap.html is the image's /page/man_ikvm_html5_bootstrap.www, its 1 tag(s) filled in by the CGI, its CSRF script aside"
    );
    assert!(
        !compared.iter().any(|compared| compared.said().contains("dGVzdC1zZXNzaW9u")),
        "a session's value is never said"
    );
    assert_eq!(compared[4].said(), "note: login.cgi.html is no file of the image's web filesystem (a CGI's answer)");

    assert_eq!(served::fills("a $(X) b $(Y)\n", "a 1 b \n"), Some(2));
    assert_eq!(served::fills("a $(X) b\n", "a 1\n2 b\n"), None, "a tag fills one line at most");
    assert_eq!(served::fills("a $(X) b\n", "a 1 b\nmore"), None);
}
