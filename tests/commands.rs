//! `check` and `build` (src/commands.rs) on an image laid out as 3.90's, in a zip as Supermicro's (src/testing.rs):
//! what `check` says of it, of what the BMC serves and of another firmware, and what `build` writes, and refuses to.

use x10_ikvm_fix::commands::{build, check, files_under};
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::testing;

#[test]
fn check_says_what_the_image_holds_and_compares_what_the_bmc_serves() {
    let dir = tempfile::tempdir().unwrap();
    let bin = testing::web_image();
    let zip = testing::zip("TEST.bin", &bin);
    let firmware = testing::firmware(&bin, &zip);
    let file = dir.path().join("TEST.zip");
    std::fs::write(&file, &zip).unwrap();
    let served = dir.path().join("served");
    std::fs::create_dir_all(served.join("novnc/include")).unwrap();
    std::fs::write(served.join("novnc/include/keyboard.js"), testing::KEYBOARD).unwrap();
    std::fs::write(served.join("man_ikvm_html5_bootstrap.html"), testing::PAGE.replace("$(SID)", "a-session-value"))
        .unwrap();
    std::fs::write(served.join("login.cgi.html"), "<html></html>").unwrap();
    let extract = dir.path().join("originals");

    let (ok, said) = check(&file, Some(&served), Some(&extract), &firmware).unwrap();
    assert!(ok, "{said}");
    for line in [
        "the image in it: TEST.bin",
        "ok the image reads whole: each image's CRC-32, the uImage's, both cramfs's and the footer checked; the partitions as its kernel's own MTD table gives them:",
        "  0x0100000-0x0400000 nvram: zeros",
        "the footer at 0x",
        "ok a repack with no change is the same 33554432 bytes",
        "ok each of the patch's 2 diffs applies, as does its change of /lib/libipmi.so, and gives the file the patch gives, by its SHA-256",
        "ok each of the table's 106 keys comes out through the BMC's Keymap as its own USB HID usage",
        "  /js/empty.js 0 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "ok novnc/include/keyboard.js is the image's /novnc/include/keyboard.js, byte for byte",
        "ok man_ikvm_html5_bootstrap.html is the image's /page/man_ikvm_html5_bootstrap.www, its 1 tag(s) filled in by the CGI, its CSRF script aside",
        "note: login.cgi.html is no file of the image's web filesystem (a CGI's answer)",
    ] {
        assert!(said.contains(line), "{line:?} in\n{said}");
    }
    assert!(said.contains("  [img]: 1700000 "), "the index's entries, with their CRC-32s");
    assert!(!said.contains("a-session-value"));
    assert_eq!(std::fs::read(extract.join("novnc/include/keyboard.js")).unwrap(), testing::KEYBOARD.as_bytes());
    assert_eq!(std::fs::read(extract.join("page/man_ikvm_html5_bootstrap.www")).unwrap(), testing::PAGE.as_bytes());
    assert_eq!(std::fs::read(extract.join("lib/libipmi.so")).unwrap(), testing::library());

    // What the BMC serves, changed: not OK.
    std::fs::write(served.join("novnc/include/keyboard.js"), "var changed;").unwrap();
    let (ok, said) = check(&file, Some(&served), None, &firmware).unwrap();
    assert!(!ok);
    assert!(said.contains("NOT OK novnc/include/keyboard.js isn't the image's /novnc/include/keyboard.js"), "{said}");
    let paths: Vec<String> = files_under(&served).unwrap().into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, ["login.cgi.html", "man_ikvm_html5_bootstrap.html", "novnc/include/keyboard.js"]);
}

#[test]
fn check_says_another_firmware_isnt_the_patchs_and_reads_it_all_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let bin = testing::web_image();
    let firmware = testing::firmware(&bin, &testing::zip("TEST.bin", &bin));
    let mut other = bin.clone();
    other[0x1_0000] = 0x00;
    let file = dir.path().join("OTHER.bin");
    std::fs::write(&file, &other).unwrap();
    let (ok, said) = check(&file, None, None, &firmware).unwrap();
    assert!(!ok);
    assert!(said.starts_with("NOT OK the image's SHA-256 is "), "{said}");
    assert!(
        said.contains("ok a repack with no change is the same 33554432 bytes"),
        "a byte after U-Boot's image, outside every CRC"
    );
}

#[test]
fn build_writes_the_patched_image_and_its_report_and_refuses_another_firmware() {
    let dir = tempfile::tempdir().unwrap();
    let bin = testing::web_image();
    let zip = testing::zip("TEST.bin", &bin);
    let firmware = testing::firmware(&bin, &zip);
    let file = dir.path().join("TEST.zip");
    std::fs::write(&file, &zip).unwrap();
    let out = dir.path().join("out");

    let (built, said) = build(&file, &out, &firmware).unwrap();
    assert!(built, "{said}");
    assert!(said.contains("ok the patched image: 33554432 bytes, SHA-256 "), "{said}");
    assert!(said.contains("Nothing was sent to any BMC"));
    let image = std::fs::read(out.join("TEST_ikvm-fix.bin")).unwrap();
    let report = std::fs::read_to_string(out.join("TEST_ikvm-fix.txt")).unwrap();
    let after = Image::parse(&image).unwrap();
    assert_eq!(after.web.read("/page/man_ikvm_html5_bootstrap.www").unwrap(), testing::PAGE_PATCHED.as_bytes());
    assert!(report.contains("The byte ranges that differ from the original"), "{report}");
    let summary = said.split("ok the patched image: 33554432 bytes, SHA-256 ").nth(1).unwrap();
    assert_eq!(x10_ikvm_fix::sha256(&image), summary[..64], "the summary names what was written");

    let other = dir.path().join("OTHER.bin");
    std::fs::write(&other, &bin[..bin.len() - 1]).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let (built, said) = build(&other, &elsewhere, &firmware).unwrap();
    assert!(!built);
    assert!(
        said.contains("NOT OK nothing built: the patch is for a test firmware laid out as 3.90, TEST.bin, alone"),
        "{said}"
    );
    assert!(!elsewhere.exists(), "nothing written");
}
