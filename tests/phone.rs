//! The iKVM page on a phone, in a real browser (tests/browser), as the lines of the patch's own diffs make it, and on a
//! desktop, whose console they leave as version 0.1.0 had it.
//!
//! `cargo test`, CI's too, applies the diffs in patches/ to stand-ins for 3.90's page, display.js and input.js, which
//! hold nothing of 3.90's but the few lines the diffs carry (x10_ikvm_fix::testing::stand_in, tests/fixtures), and runs
//! what comes out: the whole of the server's screen in the window, whatever its resolution, as the window turns and the
//! browser's bars come and go; a finger on the pixel it touches; the menu and the virtual keyboard in its reach; no
//! dialog that the browser can't record the picture; and a desktop's console, each element where version 0.1.0's diffs,
//! applied to the same stand-ins, put it.
//!
//! By hand, with Supermicro's zip, the same on 3.90's own three files; and then all of 3.90's console, on a stand-in for
//! the BMC that sends a test picture as the BMC sends the server's screen (tests/fixtures/bmc.js): the menu, a macro, the
//! power control, Preference and the virtual keyboard tapped, and what they send; and a desktop's console pixel by pixel
//! against version 0.1.0's. Their screenshots go to target/tmp/phone:
//!
//!     BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip cargo test --test phone -- --ignored

mod browser;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use browser::{Chrome, Device, NAMES, Site, Tab, candidates};
use serde_json::{Value, json};
use x10_ikvm_fix::diff::Diff;
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::live::REDIRECT;
use x10_ikvm_fix::patch::{X10_390, load};
use x10_ikvm_fix::testing::{as_served, stand_in};

const PAGE: &str = "/page/man_ikvm_html5_bootstrap.www";
const DISPLAY: &str = "/novnc/include/display.js";
const INPUT: &str = "/novnc/include/input.js";

/// Resolutions a server shows: its text mode's, its BIOS's, and Windows', to the most the BMC takes.
const SCREENS: [(u32, u32); 6] = [(720, 400), (640, 480), (800, 600), (1024, 768), (1280, 1024), (1920, 1200)];

/// An iPhone's Safari, its bars showing: upright, and on its side between the two safe areas.
const UPRIGHT: (u32, u32) = (390, 664);
const ASIDE: (u32, u32) = (750, 342);

/// What the toolbar's buttons take of the window, across: display.js's Display.TOOLBAR.
const TOOLBAR: f64 = 50.0;

/// The buttons a phone has beside the picture: the menu's, and the virtual keyboard's.
const BUTTONS: [&str; 2] = [".navbar-toggle", ".keyboardInputInitiator"];

/// Whether the menu is folded away, as a script says it.
const FOLDED: &str = "document.querySelector('#navbar').getClientRects().length === 0";

/// Whose diffs make a console: the patch's own, or version 0.1.0's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    Current,
    First,
}

/// `file`, 3.90's own at `path` or its stand-in, changed by `version`'s diff of it.
fn changed(path: &str, file: &[u8], version: Version) -> String {
    diffs(path)[version as usize].apply(std::str::from_utf8(file).unwrap()).unwrap()
}

/// The patch's diff of the file at `path`, and version 0.1.0's: the same one, if it hasn't changed since.
fn diffs(path: &str) -> [Diff; 2] {
    let patch = X10_390.patches.iter().find(|patch| patch.path == path).unwrap();
    let first = patch.earlier.iter().find(|earlier| earlier.version == "0.1.0").map_or(patch.diff, |first| first.diff);
    [patch.diff, first].map(|diff| Diff::parse(diff).unwrap())
}

/// What a console is made of before any diff, by its path: 3.90's page, display.js and input.js, or the stand-ins for
/// them, and the stylesheets the page asks for.
struct Originals(BTreeMap<String, Vec<u8>>);

impl Originals {
    /// The stand-ins; the page's has the few rules it needs of 3.90's stylesheets in it.
    fn stand_ins() -> Originals {
        let scaffolds = [
            (PAGE, include_str!("fixtures/man_ikvm_html5_bootstrap.www.scaffold")),
            (DISPLAY, include_str!("fixtures/display.js.scaffold")),
            (INPUT, include_str!("fixtures/input.js.scaffold")),
        ];
        Originals(scaffolds.map(|(path, scaffold)| (path.into(), stand_in(&diffs(path), scaffold).into_bytes())).into())
    }

    /// 3.90's own, by hand.
    fn of_390() -> Originals {
        let mut files = web_files();
        files.retain(|path, _| [PAGE, DISPLAY, INPUT].contains(&path.as_str()) || path.ends_with(".css"));
        Originals(files)
    }

    /// The console `version`'s diffs make of them, with fixtures/console.js for the rest of 3.90's scripts, open as
    /// `device`.
    fn open(&self, chrome: &Chrome, version: Version, device: Device, (width, height): (u32, u32)) -> Tab {
        let mut files = BTreeMap::new();
        for (path, original) in &self.0 {
            let patched = X10_390.patches.iter().any(|patch| patch.path == path);
            let file = if patched { changed(path, original, version).into_bytes() } else { original.clone() };
            files.insert(path.clone(), file);
        }
        files.insert(REDIRECT.into(), as_served(&changed(PAGE, &self.0[PAGE], version)).into_bytes());
        files.insert("/novnc/include/util.js".into(), include_bytes!("fixtures/console.js").to_vec());
        let mut tab = chrome.open(&Site::serve(files).page(), device, width, height);
        tab.until("console_.ready");
        tab
    }
}

/// The server at a resolution, and the picture laid out.
fn show(tab: &mut Tab, (width, height): (u32, u32)) {
    tab.eval(&format!("console_.display.resize({width}, {height})"));
    tab.settle();
}

/// An element's box in the window: its left, its top, its width and its height.
fn place(tab: &mut Tab, selector: &str) -> [f64; 4] {
    let place = tab.eval(&format!(
        "(function (box) {{ return [box.left, box.top, box.width, box.height]; }})(document.querySelector({selector:?}).getBoundingClientRect())"
    ));
    serde_json::from_value(place).unwrap()
}

/// Whether the box is within the window, `width` by `height`, a browser's rounding, to a 64th of a pixel, aside.
fn within([left, top, across, down]: [f64; 4], (width, height): (u32, u32)) -> bool {
    left > -0.05 && top > -0.05 && left + across < f64::from(width) + 0.05 && top + down < f64::from(height) + 0.05
}

fn apart(one: [f64; 4], other: [f64; 4]) -> bool {
    let before = |a: f64, across: f64, b: f64| a + across < b + 0.01;
    before(one[0], one[2], other[0])
        || before(other[0], other[2], one[0])
        || before(one[1], one[3], other[1])
        || before(other[1], other[3], one[1])
}

/// A finger on the middle of the first element `selector` finds, once it is still, and scrolled to in the menu or the
/// dialog it is in, as a finger scrolls it: in the window, and nothing over it.
fn tap(tab: &mut Tab, window: (u32, u32), selector: &str) {
    tab.until(&format!("document.querySelector({selector:?}).getClientRects().length"));
    tab.settle();
    tab.until("document.getAnimations().length === 0");
    tab.eval(&format!("document.querySelector({selector:?}).scrollIntoView({{block: 'nearest'}})"));
    tab.settle();
    // Neither scrolls for a finger, though a script can.
    assert_eq!(tab.eval("document.documentElement.scrollTop + document.body.scrollTop"), 0, "to reach {selector}");
    let [left, top, across, down] = place(tab, selector);
    assert!(within([left, top, across, down], window), "{selector} isn't whole in {window:?}: {left}, {top}");
    let (x, y) = (left + across / 2.0, top + down / 2.0);
    let there = format!("document.querySelector({selector:?}).contains(document.elementFromPoint({x}, {y}))");
    assert_eq!(tab.eval(&there), true, "something is over {selector} in {window:?}");
    tab.touch(&[(x, y)]);
}

// ---------------------------------------------------------------------------------------------------------------------
// What the tests check, on the stand-ins or on 3.90's own files.

/// The server's `screen` whole in a phone's `window`, as large as it can be with its proportions kept, and clear of the
/// buttons, which are a finger's size.
fn assert_whole(tab: &mut Tab, screen: (u32, u32), window: (u32, u32)) {
    let picture = place(tab, "#noVNC_canvas");
    let buttons = BUTTONS.map(|button| place(tab, button));
    let said = format!("{screen:?} in {window:?}: the picture {picture:?}, the buttons {buttons:?}");

    let (w, h) = (f64::from(screen.0), f64::from(screen.1));
    let (across, down) = (f64::from(window.0), f64::from(window.1));
    let under = (across / w).min((down - TOOLBAR) / h);
    let beside = ((across - TOOLBAR) / w).min(down / h);
    assert!((picture[2] - w * under.max(beside)).abs() < 0.05, "not as large as it can be: {said}");
    assert!((picture[2] / picture[3] - w / h).abs() < 0.002, "its proportions not kept: {said}");
    assert!(within(picture, window), "not whole in the window: {said}");
    assert!(apart(buttons[0], buttons[1]), "a button over the other: {said}");
    for button in buttons {
        assert!(within(button, window) && button[2] >= 44.0 && button[3] >= 44.0, "not a finger's: {said}");
        assert!(apart(picture, button), "a button over the picture: {said}");
    }
}

/// The whole of the server's screen in a phone's window, at every resolution and in every window, and as one becomes
/// another.
fn check_the_whole_screen(chrome: &Chrome, originals: &Originals) {
    let windows = [
        UPRIGHT,
        // The browser's bars gone, then back.
        (390, 745),
        UPRIGHT,
        // Turned, and its bars gone.
        ASIDE,
        (750, 390),
        // An Android phone, both ways; two apps side by side on it; a tablet, both ways.
        (393, 727),
        (873, 298),
        (422, 342),
        (820, 1106),
        (1180, 746),
    ];
    let mut tab = originals.open(chrome, Version::Current, Device::Phone, UPRIGHT);
    let mut shown = SCREENS[0];
    show(&mut tab, shown);
    for window in windows {
        // Turned, or its bars gone or back, and nothing new from the server: the picture follows by itself.
        tab.size(window.0, window.1);
        tab.settle();
        assert_whole(&mut tab, shown, window);
        for screen in SCREENS {
            show(&mut tab, screen);
            assert_whole(&mut tab, screen, window);
            shown = screen;
        }
        assert_eq!(tab.eval(FOLDED), true, "the menu is open over the picture in {window:?}");
        let page = tab.eval("[document.documentElement.scrollWidth, document.documentElement.scrollHeight]");
        assert_eq!(page, json!([window.0, window.1]), "the page scrolls");
    }
    // Preference's scale, which nav_ui.js sets at the first frame, is a desktop's.
    let fitted = place(&mut tab, "#noVNC_canvas");
    tab.eval("console_.display.set_scale(0.5)");
    assert_eq!(place(&mut tab, "#noVNC_canvas"), fitted);
}

/// A finger sent as the server's pixel it is on, right under a button too, at the picture's edge once it slid off, and
/// not at all well off it.
fn check_a_finger(chrome: &Chrome, originals: &Originals) {
    let mut tab = originals.open(chrome, Version::Current, Device::Phone, UPRIGHT);
    // Smaller than the server's screen upright and aside; larger, on a tablet.
    for (window, (width, height)) in [(UPRIGHT, (1024, 768)), (ASIDE, (1280, 1024)), ((1180, 746), (640, 480))] {
        tab.size(window.0, window.1);
        show(&mut tab, (width, height));
        let [left, top, across, down] = place(&mut tab, "#noVNC_canvas");
        let at = |x: u32, y: u32| {
            let (x, y) = ((f64::from(x) + 0.5) / f64::from(width), (f64::from(y) + 0.5) / f64::from(height));
            (left + x * across, top + y * down)
        };
        let (right, bottom) = (width - 1, height - 1);
        let mut pixels =
            vec![(2, 2), (right - 2, 2), (2, bottom - 2), (right - 2, bottom - 2), (width / 2, height / 3)];
        if window == UPRIGHT {
            // Right under each button, 3 px from it: a touch there is the button's to Chrome, unless the picture has a
            // style of its own for one, which the page gives it.
            pixels.extend(BUTTONS.map(|button| {
                let [button_left, _, button_across, _] = place(&mut tab, button);
                (((button_left + button_across / 2.0 - left) / across * f64::from(width)) as u32, 0)
            }));
        }
        let mut touched = |points: &[(f64, f64)]| {
            tab.eval("console_.sent = []");
            tab.touch(points);
            tab.eval("console_.sent")
        };
        // Chrome gives a finger's place to a hundredth of a pixel or so, the server's pixel give or take one.
        let near = |sent: &Value, what: &str, x: u32, y: u32| {
            let pixel = |at: usize| sent[at].as_f64().unwrap_or(f64::NAN);
            assert!(
                sent[0] == what && (pixel(1) - f64::from(x)).abs() <= 1.0 && (pixel(2) - f64::from(y)).abs() <= 1.0,
                "{what} at {x}, {y} on {width}x{height} in {window:?} sent {sent}"
            );
        };
        // Each of these at least 60 of the server's pixels from the rest: a tap nearer than that to one within half a
        // second is a double click to noVNC, sent where the first was.
        for (x, y) in pixels {
            let sent = touched(&[at(x, y)]);
            near(&sent[0], "down", x, y);
            near(&sent[1], "up", x, y);
            assert_eq!(sent.as_array().unwrap().len(), 2, "{sent}");
        }
        let sent = touched(&[at(width / 4, height / 2), at(width / 2, height / 2), at(right - 5, bottom - 5)]);
        near(&sent[0], "down", width / 4, height / 2);
        near(&sent[1], "move", width / 2, height / 2);
        near(&sent[2], "move", right - 5, bottom - 5);
        // Dragged off the picture, whose edge it keeps to.
        let sent = touched(&[at(width / 2, height / 2), (0.0, 0.0), (left + across + 20.0, top + down + 20.0)]);
        assert_eq!(sent[1], json!(["move", 0, 0]));
        assert_eq!(sent[2], json!(["move", right, bottom]));
        // Well under the picture, or beside it: nothing. Nearer, Chrome takes the finger to be on its edge.
        let beyond = if window == UPRIGHT { (195.0, top + down + 30.0) } else { (left - 30.0, 300.0) };
        assert_eq!(touched(&[beyond]), json!([]), "a finger off the picture, in {window:?}");
    }
}

/// A desktop's console: at 100 %, from the window's left edge, however narrow the window, then at the scale chosen, kept
/// as the server's resolution changes; and each element of it, and what the mouse sends, as version 0.1.0 had it.
fn check_a_desktop(chrome: &Chrome, originals: &Originals) {
    let [first, current] = [Version::First, Version::Current].map(|version| {
        let mut tab = originals.open(chrome, version, Device::Desktop, (1440, 900));
        assert_eq!(tab.eval("document.documentElement.className"), "");
        let mut seen = Vec::new();
        for (window, screen, scale) in [
            ((1440, 900), (1024, 768), 1.0),
            ((390, 664), (1024, 768), 1.0),
            ((1440, 900), (1024, 768), 0.5),
            ((1440, 900), (1280, 1024), 0.5),
        ] {
            tab.size(window.0, window.1);
            if scale != 1.0 {
                tab.eval(&format!("console_.display.set_scale({scale}); console_.mouse.set_scale({scale})"));
            }
            show(&mut tab, screen);
            let said = format!("{version:?}, {screen:?} at {scale} in {window:?}");
            let [left, top, across, down] = place(&mut tab, "#noVNC_canvas");
            assert_eq!([across, down], [f64::from(screen.0) * scale, f64::from(screen.1) * scale], "{said}");
            assert!(left < 10.0, "{left}, not the window's left edge: {said}");
            // The console alone, the page's first <div>: what follows it is dialogs, the one taken out among them.
            let laid_out = tab.eval(
                "Array.from(document.querySelectorAll('body > div:first-of-type, body > div:first-of-type *')).map(function (element) {
                    var box = element.getBoundingClientRect();
                    return [element.tagName, box.left, box.top, box.width, box.height];
                })",
            );
            assert!(laid_out.as_array().unwrap().len() > 20, "{said}: {laid_out}");
            tab.eval("console_.sent = []");
            tab.mouse(left + 100.0, top + 50.0);
            let sent = tab.eval("console_.sent");
            let (x, y) = (100.0 / scale, 50.0 / scale);
            assert_eq!(sent[1], json!(["down", x as u32, y as u32]), "{said}");
            assert_eq!(sent[2], json!(["up", x as u32, y as u32]), "{said}");
            assert!(sent.as_array().unwrap().len() > 3, "no wheel: {said}: {sent}");
            seen.push((laid_out, sent));
        }
        seen
    });
    assert_eq!(current, first);
}

/// No dialog that the browser can't record the picture, in the page or opened, in a browser other than Chrome, where
/// version 0.1.0 had one; and the page's others still there.
fn check_no_dialog(chrome: &Chrome, originals: &Originals) {
    for device in [Device::Phone, Device::DesktopSafari] {
        for (version, there) in [(Version::First, true), (Version::Current, false)] {
            let mut tab = originals.open(chrome, version, device, UPRIGHT);
            let opened = if there { json!(["VideoRecordingModal"]) } else { json!([]) };
            assert_eq!(tab.eval("console_.opened"), opened, "{version:?} on {device:?}");
            let dialogs =
                "['VideoRecordingModal', 'UserListModal'].map(function (id) { return !!document.getElementById(id); })";
            assert_eq!(tab.eval(dialogs), json!([there, true]), "{version:?} on {device:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// In CI: the patch's diffs on the stand-ins.

#[test]
fn a_phone_shows_the_whole_of_the_servers_screen_as_large_as_it_can_at_every_resolution_and_turn() {
    check_the_whole_screen(&Chrome::start(), &Originals::stand_ins());
}

#[test]
fn a_finger_lands_on_the_pixel_it_touches_and_one_that_slides_off_stays_at_the_edge() {
    check_a_finger(&Chrome::start(), &Originals::stand_ins());
}

#[test]
fn a_desktops_console_is_laid_out_and_clicked_as_version_0_1_0s() {
    check_a_desktop(&Chrome::start(), &Originals::stand_ins());
}

#[test]
fn no_dialog_opens_that_the_browser_cant_record_the_picture() {
    check_no_dialog(&Chrome::start(), &Originals::stand_ins());
}

#[test]
fn the_menu_and_the_virtual_keyboard_open_in_reach_of_a_finger_and_close_again() {
    let (chrome, originals) = (Chrome::start(), Originals::stand_ins());
    for window in [UPRIGHT, ASIDE] {
        let mut tab = originals.open(&chrome, Version::Current, Device::Phone, window);
        show(&mut tab, (1024, 768));
        // The menu: whole in the window, its last item reached, though it is longer than the window; a menu in it opens
        // and leaves it open, and what is chosen closes it.
        tap(&mut tab, window, BUTTONS[0]);
        let menu = place(&mut tab, "#navbar");
        assert!(within(menu, window) && menu[2] >= 200.0, "{menu:?} in {window:?}");
        tap(&mut tab, window, "#power > a");
        tap(&mut tab, window, "#reset");
        assert_eq!(tab.eval(FOLDED), true, "what was chosen left the menu open in {window:?}");

        // The virtual keyboard: across the window's foot, each of its keys in the window; upright, clear of the picture;
        // its X, a finger's size, closes it.
        tap(&mut tab, window, BUTTONS[1]);
        tab.settle();
        let keyboard = place(&mut tab, "#keyboardInputMaster");
        assert!(within(keyboard, window), "{keyboard:?} in {window:?}");
        assert_eq!(keyboard[2], f64::from(window.0), "{keyboard:?} in {window:?}");
        assert!((keyboard[1] + keyboard[3] - f64::from(window.1)).abs() < 0.05, "{keyboard:?} in {window:?}");
        let picture = place(&mut tab, "#noVNC_canvas");
        assert!(window == ASIDE || apart(picture, keyboard), "{keyboard:?} over the picture, {picture:?}");
        let keys = tab.eval(
            "Array.from(document.querySelectorAll('#keyboardInputMaster td td')).map(function (key) {
                var box = key.getBoundingClientRect();
                return [box.left, box.top, box.width, box.height];
            })",
        );
        let keys: Vec<[f64; 4]> = serde_json::from_value(keys).unwrap();
        assert!(keys.len() > 40 && keys.iter().all(|key| within(*key, window)), "{keys:?} in {window:?}");
        let close = place(&mut tab, "#keyboardInputMaster strong");
        assert!(close[2] >= 44.0 && close[3] >= 30.0, "{close:?}");
        tap(&mut tab, window, "#keyboardInputMaster strong");
        assert_eq!(tab.eval("document.querySelector('#keyboardInputMaster') === null"), true);

        assert_eq!(tab.eval("console_.sent"), json!([]), "a tap beside the picture reached the server, in {window:?}");
    }
}

#[test]
fn the_browser_is_chrome_bins_or_one_by_its_known_names_and_with_none_the_tests_say_what_to_install() {
    assert_eq!(candidates(Some("/opt/a-chrome".into())), ["/opt/a-chrome"]);
    assert_eq!(candidates(None), NAMES);
    let Err(why) = Chrome::start_one_of(&["no-such-chrome".into(), "/nor/this-one".into()]) else {
        panic!("a browser that isn't there started");
    };
    assert_eq!(
        why,
        "these tests run the iKVM page in a real browser, and there is none: tried no-such-chrome, /nor/this-one. Install Google Chrome or Chromium, or name the one to use in CHROME_BIN"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// By hand: 3.90's own files.

/// Every file of 3.90's web filesystem, from Supermicro's zip, by its path.
fn web_files() -> BTreeMap<String, Vec<u8>> {
    let path =
        std::env::var("BMC_FIRMWARE_ZIP").expect("BMC_FIRMWARE_ZIP: the path of REDFISH_X10_390_20200717_unsigned.zip");
    let loaded = load(&std::fs::read(path).unwrap(), &X10_390).unwrap();
    assert!(loaded.known, "{:?}", loaded.said);
    let image = Image::parse(&loaded.image).unwrap();
    image.web.files().iter().map(|node| (node.path.clone(), image.web.read(&node.path).unwrap())).collect()
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn what_ci_checks_on_the_stand_ins_holds_on_390s_own_page_display_js_and_input_js() {
    let (chrome, originals) = (Chrome::start(), Originals::of_390());
    check_the_whole_screen(&chrome, &originals);
    check_a_finger(&chrome, &originals);
    check_a_desktop(&chrome, &originals);
    check_no_dialog(&chrome, &originals);
}

/// All of 3.90's console, with `version`'s diffs applied, and the stand-in for the BMC's WebSocket in the page.
fn real(version: Version) -> Site {
    let mut files = web_files();
    for patch in X10_390.patches {
        let file = changed(patch.path, &files[patch.path], version).into_bytes();
        files.insert(patch.path.into(), file);
    }
    let page = as_served(std::str::from_utf8(&files[PAGE]).unwrap());
    files.insert(REDIRECT.into(), page.replacen("<head>", "<head><script src=\"/bmc.js\"></script>", 1).into_bytes());
    files.insert("/bmc.js".into(), include_bytes!("fixtures/bmc.js").to_vec());
    Site::serve(files)
}

/// Screenshots, in target/tmp/phone.
struct Shots {
    dir: PathBuf,
    names: Vec<String>,
}

impl Shots {
    fn new() -> Shots {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("phone");
        std::fs::create_dir_all(&dir).unwrap();
        Shots { dir, names: Vec::new() }
    }

    /// `tab` as it is, a PNG, kept as `name`.
    fn take(&mut self, tab: &mut Tab, name: String) -> Vec<u8> {
        // The menu folding, or a dialog coming, takes a third of a second.
        std::thread::sleep(std::time::Duration::from_millis(500));
        tab.settle();
        let png = tab.shot();
        std::fs::write(self.dir.join(format!("{name}.png")), &png).unwrap();
        self.names.push(name);
        png
    }

    /// All of them side by side on one, `sheet`.
    fn sheet(&self, chrome: &Chrome, sheet: &str) {
        let shown = |name: &String| {
            let png = std::fs::read(self.dir.join(format!("{name}.png"))).unwrap();
            format!("<figure><img src=\"{}\"><figcaption>{name}</figcaption></figure>", url(&png))
        };
        let style = "body{display:flex;flex-wrap:wrap;align-items:flex-start;gap:12px;margin:12px;font:13px sans-serif}figure{margin:0}img{display:block;border:1px solid red;zoom:.18}";
        let page = format!("<style>{style}</style>{}", self.names.iter().map(shown).collect::<String>());
        let site = Site::serve(BTreeMap::from([(REDIRECT.to_string(), page.into_bytes())]));
        let mut tab = chrome.open(&site.page(), Device::Desktop, 1500, 900);
        tab.until("document.readyState === 'complete' && document.images.length > 0");
        let height = tab.eval("document.documentElement.scrollHeight").as_u64().unwrap();
        tab.size(1500, height as u32);
        tab.settle();
        let sheet = self.dir.join(format!("{sheet}.png"));
        std::fs::write(&sheet, tab.shot()).unwrap();
        println!("{}", sheet.display());
    }
}

/// A PNG, as a page takes one in its own text.
fn url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// The console connected, the server at 1024x768, and no dialog over it: in a browser that isn't Chrome, as a phone's,
/// 3.90's scripts hide the menu of the recording.
fn connected(chrome: &Chrome, site: &Site, device: Device, window: (u32, u32)) -> Tab {
    let mut tab = chrome.open(&site.page(), device, window.0, window.1);
    tab.until("UI.rfb._rfb_state === 'normal'");
    tab.eval("bmc.screen(1024, 768)");
    tab.settle();
    assert_eq!(tab.eval("document.querySelectorAll('.modal-backdrop, .modal.in').length"), json!(0));
    let recording = tab.eval("getComputedStyle(document.querySelector('#menuRecord')).display !== 'none'");
    assert_eq!(recording, json!(device == Device::Desktop));
    tab
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn the_real_console_opens_no_dialog_that_the_browser_cant_record_the_picture_as_version_0_1_0s_did() {
    let (chrome, first) = (Chrome::start(), real(Version::First));
    for device in [Device::Phone, Device::DesktopSafari] {
        connected(&chrome, &real(Version::Current), device, UPRIGHT);
        let mut tab = chrome.open(&first.page(), device, UPRIGHT.0, UPRIGHT.1);
        tab.until("document.querySelector('#VideoRecordingModal.in')");
    }
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn screenshots_of_the_real_console_at_each_resolution() {
    let (site, chrome, mut shots) = (real(Version::Current), Chrome::start(), Shots::new());
    let mut tab = connected(&chrome, &site, Device::Phone, UPRIGHT);
    for (held, window) in [("portrait", UPRIGHT), ("landscape", ASIDE)] {
        tab.size(window.0, window.1);
        for (width, height) in SCREENS {
            tab.eval(&format!("bmc.screen({width}, {height})"));
            shots.take(&mut tab, format!("{held}-{width}x{height}"));
        }
    }
    shots.sheet(&chrome, "sheet");
}

/// The menu opened, then each of `path` tapped in turn; the last closes it.
fn choose(tab: &mut Tab, window: (u32, u32), path: &[&str]) {
    tap(tab, window, ".navbar-toggle");
    tab.until("document.querySelector('#navbar.collapse.in')");
    for selector in path {
        tap(tab, window, selector);
    }
    tab.until("document.querySelector('#navbar.collapse:not(.in)')");
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn the_real_consoles_controls_are_reached_and_tapped_on_a_phone() {
    let (site, chrome, mut shots) = (real(Version::Current), Chrome::start(), Shots::new());
    for (held, window) in [("portrait", UPRIGHT), ("landscape", ASIDE)] {
        let mut tab = connected(&chrome, &site, Device::Phone, window);

        // The picture, by what the BMC hears: its second pixel, and its last but one.
        let [left, top, across, down] = place(&mut tab, "#noVNC_canvas");
        for (x, y) in [(2.0, 2.0), (1021.0, 765.0)] {
            tab.eval("bmc.pointers = []");
            tab.touch(&[(left + (x + 0.5) * across / 1024.0, top + (y + 0.5) * down / 768.0)]);
            let heard = tab.eval("bmc.pointers");
            for (at, mask) in [(0, 1), (1, 0)] {
                assert_eq!(heard[at]["mask"], mask, "{heard}");
                assert!((heard[at]["x"].as_f64().unwrap() - x).abs() <= 1.0, "{heard}");
                assert!((heard[at]["y"].as_f64().unwrap() - y).abs() <= 1.0, "{heard}");
            }
        }

        // The menu: Macro, Ctrl+Alt+Del; Power Control, Set Power Reset.
        tap(&mut tab, window, ".navbar-toggle");
        shots.take(&mut tab, format!("{held}-menu"));
        tap(&mut tab, window, ".navbar-toggle");
        tab.until("document.querySelector('#navbar.collapse:not(.in)')");
        let toggle = |id: &str| format!("li.dropdown:not(.dropdown-submenu):has(#{id}) > a");
        let macros = [toggle("ctrl_alt_del"), "li.dropdown-submenu:has(#ctrl_alt_del) > a".into()];
        choose(&mut tab, window, &[&macros[0], &macros[1], "#ctrl_alt_del"]);
        tab.until("bmc.keys.length === 6");
        choose(&mut tab, window, &[&toggle("power_reset"), "#power_reset"]);
        assert_eq!(tab.eval("bmc.powers"), json!([2]));

        // Preference, a dialog of the page's.
        choose(&mut tab, window, &[&toggle("preference"), "#preference"]);
        shots.take(&mut tab, format!("{held}-preference"));
        tap(&mut tab, window, "#preference_close");
        tab.until("!document.querySelector('.modal-backdrop')");

        // The virtual keyboard, whole, its keys sent, and closed again.
        tap(&mut tab, window, ".keyboardInputInitiator");
        shots.take(&mut tab, format!("{held}-keyboard"));
        let keyboard = place(&mut tab, "#keyboardInputMaster");
        assert!(within(keyboard, window), "the keyboard isn't whole in {window:?}: {keyboard:?}");
        let clear = apart([left, top, across, down], keyboard);
        assert!(clear || window == ASIDE, "upright, the keyboard {keyboard:?} is over the picture");
        tab.eval("bmc.keys = []; Array.prototype.forEach.call(document.querySelectorAll('#keyboardInputMaster td'), function (key) { if (key.textContent === 'g' && !key.querySelector('td')) { key.id = 'key_g'; } })");
        tap(&mut tab, window, "#key_g");
        assert_eq!(tab.eval("bmc.keys"), json!([{"down": true, "usage": 10}, {"down": false, "usage": 10}]));
        tap(&mut tab, window, "#keyboardInputMaster thead strong");
        assert_eq!(tab.eval("document.querySelector('#keyboardInputMaster')"), Value::Null);
    }
    shots.sheet(&chrome, "controls");
}

#[test]
#[ignore = "needs Supermicro's zip, in BMC_FIRMWARE_ZIP"]
fn the_real_console_on_a_desktop_looks_as_version_0_1_0s() {
    let (chrome, mut shots) = (Chrome::start(), Shots::new());
    // Each on a site of its own, so that neither finds the scale the other kept in the browser.
    let [first, current] = [Version::First, Version::Current].map(|version| {
        let mut tab = connected(&chrome, &real(version), Device::Desktop, (1440, 900));
        let mut look = |tab: &mut Tab, name: &str| shots.take(tab, format!("desktop-{name}-{version:?}"));
        let mut taken = vec![look(&mut tab, "1024x768")];
        tab.eval("document.querySelector('li.dropdown:has(#preference) > a').click()");
        taken.push(look(&mut tab, "menu"));
        tab.eval("document.querySelector('#preference').click()");
        taken.push(look(&mut tab, "preference"));
        tab.eval("UI.scale_level = 60; document.querySelector('#preference_close').click(); bmc.screen(1280, 1024)");
        tab.eval("document.querySelector('.keyboardInputInitiator').click()");
        taken.push(look(&mut tab, "60-percent-and-keyboard"));
        tab.size(700, 600);
        taken.push(look(&mut tab, "narrow"));
        taken
    });
    let mut tab = chrome.open("about:blank", Device::Desktop, 100, 100);
    for (at, (first, current)) in first.iter().zip(&current).enumerate() {
        // The browser's own drawing isn't the same twice: a version's differs from its own by 1 of 255, in a few pixels of
        // the toolbar's round corners.
        let found = difference(&mut tab, first, current);
        println!("screenshot {at}: {found}");
        assert!(found["most"].as_u64().is_some_and(|most| most <= 1), "screenshot {at} looks different: {found}");
    }
}

/// How two screenshots differ: how many pixels do, by how much at most in a colour of one, and the box they are in, its
/// left, top, right and bottom.
fn difference(tab: &mut Tab, one: &[u8], other: &[u8]) -> Value {
    let shots = json!([url(one), url(other)]);
    tab.eval(&format!(
        "window.shots = {shots}.map(function (url) {{ var shot = new Image(); shot.src = url; return shot; }}); 0"
    ));
    tab.until("shots.every(function (shot) { return shot.complete && shot.naturalWidth; })");
    tab.eval(
        "(function () {
            var found = { pixels: 0, most: 0, box: [Infinity, Infinity, -1, -1] };
            var data = shots.map(function (shot) {
                var canvas = document.createElement('canvas'), draw = canvas.getContext('2d');
                canvas.width = shot.naturalWidth;
                canvas.height = shot.naturalHeight;
                draw.drawImage(shot, 0, 0);
                return draw.getImageData(0, 0, canvas.width, canvas.height);
            });
            if (data[0].width !== data[1].width || data[0].height !== data[1].height) { return 'another size'; }
            for (var at = 0; at < data[0].data.length; at += 4) {
                var most = 0, x = at / 4 % data[0].width, y = Math.floor(at / 4 / data[0].width);
                for (var c = 0; c < 4; c++) { most = Math.max(most, Math.abs(data[0].data[at + c] - data[1].data[at + c])); }
                if (most === 0) { continue; }
                found.pixels++;
                found.most = Math.max(found.most, most);
                found.box = [Math.min(found.box[0], x), Math.min(found.box[1], y),
                    Math.max(found.box[2], x), Math.max(found.box[3], y)];
            }
            return found;
        })()",
    )
}
