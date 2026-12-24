//! The library every update goes through, holding the running system before the first erase (src/library.rs), on one laid
//! out as 3.90's (src/testing.rs): three places changed and no other byte, and any other library refused.

use x10_ikvm_fix::library::{CODE, CODE_AT, DATA_AT, ERASE, FIRST_ERASE_AT, call, held};
use x10_ikvm_fix::patch::differing;
use x10_ikvm_fix::testing;

#[test]
fn only_the_first_erases_call_the_new_code_and_the_codes_length_change() {
    let library = testing::library();
    assert_eq!(library[FIRST_ERASE_AT..FIRST_ERASE_AT + 4], call(FIRST_ERASE_AT, ERASE));
    let changed = held(&library).unwrap();
    assert_eq!(changed.len(), library.len(), "nothing moves");
    assert_eq!(changed[FIRST_ERASE_AT..FIRST_ERASE_AT + 4], call(FIRST_ERASE_AT, CODE_AT));
    let end = CODE_AT + CODE.len();
    assert_eq!(changed[CODE_AT..end], *CODE);
    // The code's program header is the first, 52 bytes in: its length in the file and in memory.
    assert_eq!(changed[68..76], [(end as u32).to_le_bytes(), (end as u32).to_le_bytes()].concat());
    let places = [68..76, FIRST_ERASE_AT..FIRST_ERASE_AT + 4, CODE_AT..end];
    for range in differing(&library, &changed, 1) {
        assert!(places.iter().any(|place| place.start <= range.start && range.end <= place.end), "{range:x?}");
    }
}

#[test]
fn the_code_is_arms_begins_with_its_own_code_and_leaves_room() {
    // `push {r4, lr}`: it is called as erase_Symbol was, from process_image, whose r4 it keeps.
    assert_eq!(CODE[..4], 0xE92D_4010u32.to_le_bytes());
    assert!(CODE.len().is_multiple_of(4) && CODE_AT + CODE.len() <= DATA_AT, "{} bytes", CODE.len());
}

#[test]
fn a_library_laid_out_otherwise_is_refused() {
    let refused = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut library = testing::library();
        change(&mut library);
        held(&library).unwrap_err().to_string()
    };
    assert_eq!(refused(&|library| library.clear()), "it isn't a 32-bit ELF file");
    assert_eq!(refused(&|library| library[4] = 2), "it isn't a 32-bit ELF file", "a 64-bit one");
    assert_eq!(refused(&|library| library[42] = 40), "its program headers don't read as an ELF file's");
    assert_eq!(refused(&|library| library[52] = 6), "it has 1 segments to load, not two");
    let elsewhere = "its code isn't 0x129980 bytes from its start, its data after it from 0x12a000: ";
    assert!(refused(&|library| library[68] = 0x84).starts_with(elsewhere), "code of another length");
    let gap = "something lies between its code and its data";
    assert_eq!(refused(&|library| library[CODE_AT] = 1), gap);
    assert_eq!(refused(&|library| library[DATA_AT - 1] = 1), gap);
    assert_eq!(refused(&|library| library[FIRST_ERASE_AT] ^= 1), "erase_Symbol isn't called at 0x102cc0");
    assert!(refused(&|library| *library = held(library).unwrap()).starts_with(elsewhere), "one changed already");
}
