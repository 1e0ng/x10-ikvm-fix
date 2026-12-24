//! `/lib/libipmi.so` of 3.90, whose `process_image` every update of the BMC goes through, the web page's, IPMI's,
//! Redfish's and `/bin/fw_update`'s, made to hold the running system in memory before it erases the flash the system
//! runs from (the README, "Why an update could kill the BMC"; hold/, which says how).
//!
//! Three places of the file change, and no other byte:
//!
//! - the call that begins the first erase, `bl erase_Symbol` in `process_image`, calls hold/'s code instead, which goes
//!   on to `erase_Symbol` once the system is held, or returns to `process_image`'s caller with nothing erased;
//! - that code lies where the library's own code ends, in the zeros that fill its last page before its data;
//! - the program header that says how long the code is, says how long it is now.

use anyhow::{Result, ensure};

/// hold/'s machine code, built for [`CODE_AT`] from its source, which its tests/code.rs proves.
pub const CODE: &[u8] = include_bytes!("../hold/code.arm");

/// Where the library's own code ends: its offset in the file, and its address.
pub const CODE_AT: usize = 0x12_9980;
/// Where its data begins in the file: the code's last page ends here.
pub const DATA_AT: usize = 0x12_A000;
/// `process_image`'s call of `erase_Symbol`, before which an update has changed nothing of the flash.
pub const FIRST_ERASE_AT: usize = 0x10_2CC0;
/// The library's entry for its own `erase_Symbol`, which that call goes through.
pub const ERASE: usize = 0x3_96E8;

/// ARM's `bl`, at `from`, to `to`.
pub fn call(from: usize, to: usize) -> [u8; 4] {
    let words = (to as i64 - (from as i64 + 8)) / 4;
    (0xEB00_0000 | (words as u32 & 0xFF_FFFF)).to_le_bytes()
}

fn word(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

/// The two segments of `library` that are loaded, each its program header's place, its place in the file, its address,
/// its length there and in memory, and whether it is code.
fn segments(library: &[u8]) -> Result<[(usize, [usize; 4], bool); 2]> {
    ensure!(library.len() > DATA_AT && library.starts_with(b"\x7fELF\x01\x01\x01"), "it isn't a 32-bit ELF file");
    let (headers, size, count) = (word(library, 28), word(library, 40) >> 16, word(library, 44) & 0xFFFF);
    ensure!(size == 32 && headers + count * size <= library.len(), "its program headers don't read as an ELF file's");
    let loaded: Vec<(usize, [usize; 4], bool)> = (0..count)
        .map(|number| headers + number * size)
        .filter(|&at| word(library, at) == 1)
        .map(|at| (at, [4, 8, 16, 20].map(|field| word(library, at + field)), word(library, at + 24) & 1 == 1))
        .collect();
    <[_; 2]>::try_from(loaded).map_err(|loaded| anyhow::anyhow!("it has {} segments to load, not two", loaded.len()))
}

/// `library`, 3.90's own, with the system held before the first erase. An error if it isn't laid out as 3.90's: its code
/// from the file's start to [`CODE_AT`], then nothing but zeros to its data, and `erase_Symbol` called where it is.
pub fn held(library: &[u8]) -> Result<Vec<u8>> {
    let [(header, code, true), (_, [data, ..], false)] = segments(library)? else {
        anyhow::bail!("its segments aren't its code, then its data");
    };
    ensure!(
        code == [0, 0, CODE_AT, CODE_AT] && data == DATA_AT,
        "its code isn't {CODE_AT:#x} bytes from its start, its data after it from {DATA_AT:#x}: {code:x?}, {data:#x}"
    );
    ensure!(library[CODE_AT..DATA_AT].iter().all(|&byte| byte == 0), "something lies between its code and its data");
    ensure!(
        library[FIRST_ERASE_AT..FIRST_ERASE_AT + 4] == call(FIRST_ERASE_AT, ERASE),
        "erase_Symbol isn't called at {FIRST_ERASE_AT:#x}"
    );
    let end = CODE_AT + CODE.len();
    ensure!(end <= DATA_AT, "bmc-hold's code, {} bytes, is more than the page has room for", CODE.len());

    let mut held = library.to_vec();
    held[FIRST_ERASE_AT..FIRST_ERASE_AT + 4].copy_from_slice(&call(FIRST_ERASE_AT, CODE_AT));
    held[CODE_AT..end].copy_from_slice(CODE);
    for length in [header + 16, header + 20] {
        held[length..length + 4].copy_from_slice(&(end as u32).to_le_bytes());
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_encoded_as_arm_encodes_it() {
        // As 3.90's own: `102cc0: ebfcda88 bl 0x396e8 <erase_Symbol@plt>`, and one forward from its console_log.
        assert_eq!(call(0x10_2CC0, 0x3_96E8), 0xEBFC_DA88u32.to_le_bytes());
        assert_eq!(call(0x4_93B4, 0x3_C3A0), 0xEBFF_CBF9u32.to_le_bytes());
        assert_eq!(call(FIRST_ERASE_AT, CODE_AT), 0xEB00_9B2Eu32.to_le_bytes());
    }
}
