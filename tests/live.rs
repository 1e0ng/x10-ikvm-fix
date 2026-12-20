//! The patch applied to what a running BMC serves (src/live.rs), as `preview` applies it, on an image laid out as
//! 3.90's (src/testing.rs): the files made from the image as `build` makes them; which request asks for which patched
//! file; a script served as the patch's only in place of 3.90's own, by its SHA-256; and the iKVM page, as the BMC
//! serves it, its tags filled in and its CSRF script added, patched in flight only where it is 3.90's template filled
//! in, and only if it comes out as the patch's filled in the same.

use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::live::{Kind, Passed, Prepared, REDIRECT, pass, prepare, requested, script, url_name};
use x10_ikvm_fix::patch::{Firmware, X10_390};
use x10_ikvm_fix::{sha256, testing};

/// The synthetic image and its firmware, and the files the preview serves, made from it.
fn setup() -> (Vec<u8>, Firmware, Vec<Prepared>) {
    let bin = testing::web_image();
    let firmware = testing::firmware(&bin, &testing::zip("TEST.bin", &bin));
    let prepared = prepare(&Image::parse(&bin).unwrap(), &firmware).unwrap();
    (bin, firmware, prepared)
}

/// `template` with each `$(TAG)` filled in as the BMC's CGI fills it, a value of one line each, the session's for
/// `$(SID)`; and its CSRF script put before `</body>`, as the CGI puts it.
fn as_served(template: &str) -> String {
    let mut page = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("$(") {
        let end = start + rest[start..].find(')').unwrap();
        page.push_str(&rest[..start]);
        page.push_str(match &rest[start + 2..end] {
            "SID" => "c2Vzc2lvbi12YWx1ZQ==",
            _ => "",
        });
        rest = &rest[end + 1..];
    }
    page.push_str(rest);
    page.replace("</body>", "<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"a-csrf-token\");</script></body>")
}

#[test]
fn the_files_the_preview_serves_are_made_from_the_image_as_build_makes_them() {
    let (_, _, prepared) = setup();
    assert_eq!(prepared.len(), 2);
    let Kind::Script { patched } = &prepared[0].kind else { panic!("keyboard.js is a script") };
    assert_eq!(*patched, testing::keyboard_patched().into_bytes());
    assert!(String::from_utf8(patched.clone()).unwrap().contains("function usKeysymForCode(code)"));
    let Kind::Page { template, patched } = &prepared[1].kind else { panic!("the iKVM page is a page") };
    assert_eq!((template.as_str(), patched.as_str()), (testing::PAGE, testing::PAGE_PATCHED));
}

#[test]
fn an_image_whose_files_arent_390s_prepares_nothing() {
    let (bin, mut firmware, _) = setup();
    let mut patches = firmware.patches.to_vec();
    patches[1].original = "0000000000000000000000000000000000000000000000000000000000000000";
    firmware.patches = Box::leak(patches.into_boxed_slice());
    let error = format!("{:#}", prepare(&Image::parse(&bin).unwrap(), &firmware).unwrap_err());
    assert!(error.starts_with("/page/man_ikvm_html5_bootstrap.www has the SHA-256 "), "{error}");
}

#[test]
fn the_page_as_the_bmc_serves_it_comes_out_as_the_patchs_filled_in_the_same() {
    let (_, _, prepared) = setup();
    let page = &prepared[1];
    let served = as_served(testing::PAGE);
    let Passed::Patched { bytes, said } = pass(page, served.as_bytes()) else {
        panic!("not patched: {:?}", pass(page, served.as_bytes()));
    };
    assert_eq!(String::from_utf8(bytes).unwrap(), as_served(testing::PAGE_PATCHED));
    assert_eq!(
        said,
        "patched in flight: the BMC's page was 3.90's /page/man_ikvm_html5_bootstrap.www, its 1 tag(s) filled in, and comes out as the patch's, 1 hunk(s) applied"
    );
    assert!(!said.contains("c2Vzc2lvbi12"), "the session's value is never said");
}

#[test]
fn a_page_other_than_390s_filled_in_passes_through_as_served_and_says_why() {
    let (_, _, prepared) = setup();
    let page = &prepared[1];
    let already = as_served(testing::PAGE_PATCHED);
    assert_eq!(
        pass(page, already.as_bytes()),
        Passed::Original {
            said: "NOT patched, passed through as served: the page isn't 3.90's /page/man_ikvm_html5_bootstrap.www with its tags filled in".to_string()
        },
        "a page already patched"
    );
    let Passed::Original { said } = pass(page, b"\xff\xfe") else { panic!("bytes that aren't UTF-8 patched") };
    assert_eq!(
        said,
        "NOT patched, passed through as served: the page isn't UTF-8: invalid utf-8 sequence of 1 bytes from index 0"
    );
    // A tag's value of more than one line, which would move the lines the diff goes by: not the template filled in.
    let moved = as_served(testing::PAGE).replace("c2Vzc2lvbi12YWx1ZQ==", "one\ntwo");
    assert!(matches!(pass(page, moved.as_bytes()), Passed::Original { .. }));
}

#[test]
fn a_script_is_the_patchs_only_in_place_of_390s_own_by_its_sha256() {
    let (_, _, prepared) = setup();
    let keyboard = &prepared[0];
    let Kind::Script { patched } = &keyboard.kind else { panic!("keyboard.js is a script") };
    let original = sha256(testing::KEYBOARD.as_bytes());
    assert_eq!(
        pass(keyboard, testing::KEYBOARD.as_bytes()),
        Passed::Patched { bytes: patched.clone(), said: format!("patched: the BMC's was 3.90's, SHA-256 {original}") }
    );
    let other = sha256(b"var served;\n");
    assert_eq!(
        script(&keyboard.patch, patched, b"var served;\n"),
        Passed::Original {
            said: format!("NOT patched, passed through as served: its SHA-256 is {other}, not 3.90's {original}")
        }
    );
}

#[test]
fn a_request_asks_for_a_patched_file_by_the_path_the_bmc_serves_it_at() {
    // The real patch's four paths, each with nothing to serve: which is asked for is all this looks at.
    let prepared: Vec<Prepared> = X10_390
        .patches
        .iter()
        .map(|patch| Prepared {
            patch: *patch,
            kind: if patch.path.ends_with(".www") {
                Kind::Page { template: String::new(), patched: String::new() }
            } else {
                Kind::Script { patched: Vec::new() }
            },
        })
        .collect();
    let path = |path: &str, query: Option<&str>| requested(&prepared, path, query).map(|one| one.patch.path);
    for script in ["/novnc/include/keyboard.js", "/novnc/include/input.js", "/novnc/include/display.js"] {
        assert_eq!(path(script, None), Some(script));
        assert_eq!(path(script, Some("v=2")), Some(script), "whatever its query");
    }
    let page = "/page/man_ikvm_html5_bootstrap.www";
    assert_eq!(path("/novnc/include/nav_ui.js", None), None, "a script the patch leaves");
    assert_eq!(path(REDIRECT, Some("url_name=man_ikvm_html5_bootstrap")), Some(page));
    assert_eq!(path(REDIRECT, Some("url_name=man_ikvm_html5_bootstrap&url_type=html5")), Some(page));
    assert_eq!(path(REDIRECT, Some("url_name=man_ikvm_html5")), None, "the page that launches it");
    assert_eq!(path(REDIRECT, None), None);
    assert_eq!(path(page, None), None, "the template by its own path");
    assert_eq!(path("/novnc/include/keyboard.js.bak", None), None);
    assert_eq!(url_name(Some("time_stamp=1&url_name=first&url_name=second")), Some("first"));
    assert_eq!(url_name(Some("url_names=x")), None);
}
