//! The key table the patched keyboard.js carries, `usKeysymByCode`: for each key, by its place on the keyboard as
//! `KeyboardEvent.code` names it, the keysym a US keyboard's key there types unshifted. The viewer sends that keysym,
//! and the BMC's own Keymap, in ast2100.js, `this.Keymap=[[keysym, usage], ...]`, turns it into the USB HID usage the
//! server's keyboard sees: so each key must come out as its own usage, whatever it types on the browser's side. [`check`]
//! proves it for every key in the table, against the image's own ast2100.js and the HID Usage Tables 1.12, chapter 10.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail, ensure};

/// Where the table begins in keyboard.js, and where it ends.
pub const TABLE_START: &str = "var usKeysymByCode = {";
pub const TABLE_END: &str = "};";

/// Where the Keymap begins in ast2100.js, and where it ends.
pub const KEYMAP_START: &str = "this.Keymap=[";
pub const KEYMAP_END: &str = "]];";

/// Each key's USB HID usage on the Keyboard/Keypad page (HID Usage Tables 1.12, chapter 10), by `KeyboardEvent.code`
/// (UI Events KeyboardEvent code Values): every key of a US keyboard and its keypad the BMC's Keymap reaches. OSLeft and
/// OSRight are older Firefox's names for the Meta keys.
pub const USAGES: &[(&str, u8)] = &[
    ("KeyA", 0x04),
    ("KeyB", 0x05),
    ("KeyC", 0x06),
    ("KeyD", 0x07),
    ("KeyE", 0x08),
    ("KeyF", 0x09),
    ("KeyG", 0x0a),
    ("KeyH", 0x0b),
    ("KeyI", 0x0c),
    ("KeyJ", 0x0d),
    ("KeyK", 0x0e),
    ("KeyL", 0x0f),
    ("KeyM", 0x10),
    ("KeyN", 0x11),
    ("KeyO", 0x12),
    ("KeyP", 0x13),
    ("KeyQ", 0x14),
    ("KeyR", 0x15),
    ("KeyS", 0x16),
    ("KeyT", 0x17),
    ("KeyU", 0x18),
    ("KeyV", 0x19),
    ("KeyW", 0x1a),
    ("KeyX", 0x1b),
    ("KeyY", 0x1c),
    ("KeyZ", 0x1d),
    ("Digit1", 0x1e),
    ("Digit2", 0x1f),
    ("Digit3", 0x20),
    ("Digit4", 0x21),
    ("Digit5", 0x22),
    ("Digit6", 0x23),
    ("Digit7", 0x24),
    ("Digit8", 0x25),
    ("Digit9", 0x26),
    ("Digit0", 0x27),
    ("Enter", 0x28),
    ("Escape", 0x29),
    ("Backspace", 0x2a),
    ("Tab", 0x2b),
    ("Space", 0x2c),
    ("Minus", 0x2d),
    ("Equal", 0x2e),
    ("BracketLeft", 0x2f),
    ("BracketRight", 0x30),
    ("Backslash", 0x31),
    ("Semicolon", 0x33),
    ("Quote", 0x34),
    ("Backquote", 0x35),
    ("Comma", 0x36),
    ("Period", 0x37),
    ("Slash", 0x38),
    ("CapsLock", 0x39),
    ("F1", 0x3a),
    ("F2", 0x3b),
    ("F3", 0x3c),
    ("F4", 0x3d),
    ("F5", 0x3e),
    ("F6", 0x3f),
    ("F7", 0x40),
    ("F8", 0x41),
    ("F9", 0x42),
    ("F10", 0x43),
    ("F11", 0x44),
    ("F12", 0x45),
    ("PrintScreen", 0x46),
    ("ScrollLock", 0x47),
    ("Pause", 0x48),
    ("Insert", 0x49),
    ("Home", 0x4a),
    ("PageUp", 0x4b),
    ("Delete", 0x4c),
    ("End", 0x4d),
    ("PageDown", 0x4e),
    ("ArrowRight", 0x4f),
    ("ArrowLeft", 0x50),
    ("ArrowDown", 0x51),
    ("ArrowUp", 0x52),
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
    ("ContextMenu", 0x65),
    ("ControlLeft", 0xe0),
    ("ShiftLeft", 0xe1),
    ("AltLeft", 0xe2),
    ("MetaLeft", 0xe3),
    ("OSLeft", 0xe3),
    ("ControlRight", 0xe4),
    ("ShiftRight", 0xe5),
    ("AltRight", 0xe6),
    ("MetaRight", 0xe7),
    ("OSRight", 0xe7),
];

/// `text` from `start` to the first `end` after it, both excluded: an error unless `start` is there once.
fn between<'t>(text: &'t str, start: &str, end: &str, what: &str) -> Result<&'t str> {
    let found: Vec<usize> = text.match_indices(start).map(|(at, _)| at + start.len()).collect();
    let [from] = found[..] else {
        bail!("{what} has {} {start:?}, not one", found.len());
    };
    let to = text[from..].find(end).ok_or_else(|| anyhow!("{what}'s {start:?} has no {end:?} after it"))?;
    Ok(&text[from..from + to])
}

/// A number as JavaScript writes it: `0xff0d` or `65293`.
fn number(text: &str) -> Result<u32> {
    let text = text.trim();
    match text.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => text.parse(),
    }
    .with_context(|| format!("{text:?} isn't a number"))
}

/// keyboard.js's table: each code's keysym. An error for a code given twice, or an entry not `'Code': number`.
pub fn table(keyboard_js: &str) -> Result<BTreeMap<String, u32>> {
    let body = between(keyboard_js, TABLE_START, TABLE_END, "keyboard.js")?;
    let without_comments: String =
        body.lines().map(|line| line.split("//").next().unwrap_or_default()).collect::<Vec<_>>().join("\n");
    let mut table = BTreeMap::new();
    for entry in without_comments.split(',').map(str::trim).filter(|entry| !entry.is_empty()) {
        let (code, keysym) = entry
            .split_once(':')
            .ok_or_else(|| anyhow!("keyboard.js's table has the entry {entry:?}, not 'Code': keysym"))?;
        let code = code
            .trim()
            .strip_prefix('\'')
            .and_then(|code| code.strip_suffix('\''))
            .ok_or_else(|| anyhow!("keyboard.js's table has an unquoted code in {entry:?}"))?;
        ensure!(table.insert(code.to_string(), number(keysym)?).is_none(), "keyboard.js's table gives {code} twice");
    }
    ensure!(!table.is_empty(), "keyboard.js's table is empty");
    Ok(table)
}

/// ast2100.js's Keymap: each keysym's usage, the first entry for a keysym taken, as `keyEventInsyde`'s search takes it.
pub fn keymap(ast2100_js: &str) -> Result<BTreeMap<u32, u32>> {
    let body = between(ast2100_js, KEYMAP_START, KEYMAP_END, "ast2100.js")?;
    let mut keymap = BTreeMap::new();
    for pair in body.split("],").map(|pair| pair.trim().trim_start_matches('[')) {
        let (keysym, usage) = pair
            .split_once(',')
            .ok_or_else(|| anyhow!("ast2100.js's Keymap has the entry {pair:?}, not [keysym,usage]"))?;
        keymap.entry(number(keysym)?).or_insert(number(usage)?);
    }
    Ok(keymap)
}

/// Every key in `table` comes out, through `keymap`, as its own HID usage, and every key of [`USAGES`] is in the table:
/// an error naming each that doesn't. What was checked, said.
pub fn check(table: &BTreeMap<String, u32>, keymap: &BTreeMap<u32, u32>) -> Result<String> {
    let usages: BTreeMap<&str, u8> = USAGES.iter().copied().collect();
    let mut wrong = Vec::new();
    for (code, keysym) in table {
        let Some(&usage) = usages.get(code.as_str()) else {
            wrong.push(format!("{code} isn't a key of a US keyboard the Keymap reaches"));
            continue;
        };
        match keymap.get(keysym) {
            Some(&sent) if sent == u32::from(usage) => {}
            Some(&sent) => wrong.push(format!(
                "{code}'s keysym {keysym:#x} comes out as the usage {sent:#04x}, not its own {usage:#04x}"
            )),
            None => wrong.push(format!("{code}'s keysym {keysym:#x} isn't in the Keymap")),
        }
    }
    for code in usages.keys().filter(|code| !table.contains_key(**code)) {
        wrong.push(format!("{code} isn't in the table"));
    }
    if !wrong.is_empty() {
        bail!("the key table: {}", wrong.join("; "));
    }
    Ok(format!("each of the table's {} keys comes out through the BMC's Keymap as its own USB HID usage", table.len()))
}
