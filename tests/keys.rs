//! The key table the patch adds to keyboard.js (patches/novnc/include/keyboard.js.diff; src/keys.rs), against a US
//! keyboard's keymap as ast2100.js lays one out, written from the X11 keysym and USB HID standards (src/testing.rs):
//! each key sends the keysym of the US key at its place, unshifted, and the BMC turns that into the key's own USB HID
//! usage, whatever the browser's layout types there. The real image's own Keymap is checked the same way by `check`,
//! `build` and tests/real_image.rs.

use std::collections::BTreeMap;

use x10_ikvm_fix::keys::{self, USAGES};
use x10_ikvm_fix::testing;

fn table() -> BTreeMap<String, u32> {
    keys::table(&testing::keyboard_added()).unwrap()
}

fn keymap() -> BTreeMap<u32, u32> {
    keys::keymap(&testing::ast2100_js()).unwrap()
}

/// The usage the BMC sends for the key at `code`, by the table and the Keymap.
fn sent(code: &str) -> u32 {
    keymap()[&table()[code]]
}

#[test]
fn the_physical_s_key_sends_s_whatever_the_layout_types_there() {
    // On Dvorak, the key at QWERTY's S types "o"; the old way sent "o", which the BMC sends as the O key, and Windows'
    // Dvorak turns that key into "r".
    assert_eq!(table()["KeyS"], u32::from(b's'));
    assert_eq!(sent("KeyS"), 0x16, "the S key's own usage");
    assert_eq!(keymap()[&u32::from(b'o')], 0x12, "the old way: the O key's");
}

#[test]
fn shift_and_the_quote_key_stay_on_the_quote_key() {
    // On Dvorak, Shift and the key at QWERTY's quote type "_": the old way sent "_", the BMC's Minus key, with Shift,
    // and Windows' Dvorak turned that into "{". Now Shift goes as Shift, and the quote key as itself, unshifted.
    assert_eq!(table()["Quote"], u32::from(b'\''));
    assert_eq!(sent("Quote"), 0x34, "the quote key's own usage");
    assert_eq!(sent("ShiftLeft"), 0xe1);
    assert_eq!(sent("ShiftRight"), 0xe5);
    assert_eq!(keymap()[&u32::from(b'_')], 0x2d, "the old way: the minus key's");
    assert_eq!(
        keymap()[&u32::from(b'"')],
        0x34,
        "the Keymap sends a shifted keysym on its key too, so the table's choice of the unshifted one is the US key's own"
    );
}

#[test]
fn the_numpad_and_the_f_keys_are_covered_each_as_itself() {
    let numpad = [
        ("NumLock", 0x53),
        ("NumpadDivide", 0x54),
        ("NumpadMultiply", 0x55),
        ("NumpadSubtract", 0x56),
        ("NumpadAdd", 0x57),
        ("NumpadEnter", 0x58),
        ("Numpad1", 0x59),
        ("Numpad2", 0x5a),
        ("Numpad3", 0x5b),
        ("Numpad4", 0x5c),
        ("Numpad5", 0x5d),
        ("Numpad6", 0x5e),
        ("Numpad7", 0x5f),
        ("Numpad8", 0x60),
        ("Numpad9", 0x61),
        ("Numpad0", 0x62),
        ("NumpadDecimal", 0x63),
    ];
    for (code, usage) in numpad {
        assert_eq!(sent(code), usage, "{code}");
    }
    for number in 1..=12u32 {
        let code = format!("F{number}");
        assert_eq!(table()[&code], 0xffbe + number - 1, "{code}'s keysym, XK_F{number}");
        assert_eq!(sent(&code), 0x3a + number - 1, "{code}");
    }
    // The keypad's digits go as the keypad's: Windows' own Num Lock decides whether they type digits or move.
    assert_ne!(sent("Numpad1"), sent("Digit1"));
    assert_ne!(sent("Numpad1"), sent("End"));
}

#[test]
fn every_key_of_the_table_comes_out_as_its_own_usage_and_every_us_key_is_in_it() {
    let said = keys::check(&table(), &keymap()).unwrap();
    assert_eq!(
        said,
        format!(
            "each of the table's {} keys comes out through the BMC's Keymap as its own USB HID usage",
            USAGES.len()
        )
    );
    assert_eq!(table().len(), USAGES.len());
}

#[test]
fn a_table_that_sends_a_key_elsewhere_or_misses_one_is_refused() {
    let mut wrong = table();
    wrong.insert("KeyS".to_string(), u32::from(b'o'));
    wrong.remove("F12");
    wrong.insert("IntlBackslash".to_string(), 0x3c);
    let error = keys::check(&wrong, &keymap()).unwrap_err().to_string();
    assert_eq!(
        error,
        "the key table: IntlBackslash isn't a key of a US keyboard the Keymap reaches; KeyS's keysym 0x6f comes out as the usage 0x12, not its own 0x16; F12 isn't in the table"
    );
    let mut absent = table();
    absent.insert("Pause".to_string(), 0xfe03);
    assert!(
        keys::check(&absent, &keymap()).unwrap_err().to_string().contains("Pause's keysym 0xfe03 isn't in the Keymap")
    );
}

#[test]
fn the_table_and_the_keymap_read_as_the_scripts_write_them() {
    let script = "var a = {};\n    var usKeysymByCode = {\n        'KeyA': 0x61, 'Enter': 65293,\n        // a comment, with a comma\n        'Tab': 0xff09\n    };\n";
    let read = keys::table(script).unwrap();
    assert_eq!(
        read,
        BTreeMap::from([("Enter".to_string(), 0xff0d), ("KeyA".to_string(), 0x61), ("Tab".to_string(), 0xff09)])
    );
    assert_eq!(
        keys::table("var usKeysymByCode = { 'KeyA': 0x61, 'KeyA': 0x62 };").unwrap_err().to_string(),
        "keyboard.js's table gives KeyA twice"
    );
    assert!(keys::table("no table").is_err());
    let keymap = keys::keymap("x;this.Keymap=[[65,4],[97,\n4],[65,9]];y").unwrap();
    assert_eq!(
        keymap,
        BTreeMap::from([(65, 4), (97, 4)]),
        "the first entry for a keysym, as keyEventInsyde's search takes it"
    );
}
