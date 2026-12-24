//! Images laid out as 3.90's, small enough to build in a test: a cramfs laid out as mkcramfs 1.1 lays one out, written
//! here apart from the crate's own writer; a kernel whose MTD table is 3.90's, as a gzip'd uImage; the 32 MiB image
//! around them, with its index and ATEN's footer; a zip holding it; a keymap of a US keyboard, as ast2100.js writes
//! one; and a firmware to patch it all, as [`crate::patch::X10_390`] patches 3.90. None of it is the vendor's: each
//! file in these images is made up here, and the keymap is written from the standards it follows. And stand-ins for the
//! files 3.90's own diffs change ([`stand_in`]), so that a browser can run those diffs' lines without the vendor's.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;

use flate2::Compression;

use crate::diff::{Diff, Line};
use crate::image::{self, Entry, Footer, INDEX_AT, Index, SIZE};
use crate::library;
use crate::patch::{Change, Earlier, Firmware, Patch, X10_390};

/// 3.90's partitions, as its kernel's table gives them: name, offset, size.
pub const PARTITIONS: [(&str, u32, u32); 7] = [
    ("bootloader", 0, 0x10_0000),
    ("nvram", 0x10_0000, 0x30_0000),
    ("rootFS", 0x40_0000, 0x100_0000),
    ("kernel", 0x140_0000, 0x30_0000),
    ("webpage", 0x170_0000, 0x84_0000),
    ("all_part", 0, 0x1FC_0000),
    ("uboot_env", 0x1FC_0000, 0x1_0000),
];

/// A US keyboard's keymap, as the BMC's ast2100.js lays its Keymap out, `[keysym, usage]` for each: each X11 keysym
/// (X11's keysymdef.h) a US keyboard's key types, unshifted and shifted, and that key's USB HID usage on the
/// Keyboard/Keypad page (HID Usage Tables 1.12, chapter 10). Written here from those two standards.
pub const US_KEYMAP: &[(u32, u32)] = &[
    // Letters, lowercase then uppercase, on their keys from A (4) to Z (0x1d).
    (0x61, 0x04),
    (0x41, 0x04),
    (0x62, 0x05),
    (0x42, 0x05),
    (0x63, 0x06),
    (0x43, 0x06),
    (0x64, 0x07),
    (0x44, 0x07),
    (0x65, 0x08),
    (0x45, 0x08),
    (0x66, 0x09),
    (0x46, 0x09),
    (0x67, 0x0a),
    (0x47, 0x0a),
    (0x68, 0x0b),
    (0x48, 0x0b),
    (0x69, 0x0c),
    (0x49, 0x0c),
    (0x6a, 0x0d),
    (0x4a, 0x0d),
    (0x6b, 0x0e),
    (0x4b, 0x0e),
    (0x6c, 0x0f),
    (0x4c, 0x0f),
    (0x6d, 0x10),
    (0x4d, 0x10),
    (0x6e, 0x11),
    (0x4e, 0x11),
    (0x6f, 0x12),
    (0x4f, 0x12),
    (0x70, 0x13),
    (0x50, 0x13),
    (0x71, 0x14),
    (0x51, 0x14),
    (0x72, 0x15),
    (0x52, 0x15),
    (0x73, 0x16),
    (0x53, 0x16),
    (0x74, 0x17),
    (0x54, 0x17),
    (0x75, 0x18),
    (0x55, 0x18),
    (0x76, 0x19),
    (0x56, 0x19),
    (0x77, 0x1a),
    (0x57, 0x1a),
    (0x78, 0x1b),
    (0x58, 0x1b),
    (0x79, 0x1c),
    (0x59, 0x1c),
    (0x7a, 0x1d),
    (0x5a, 0x1d),
    // The digits, and what Shift types on them: 1 ! 2 @ 3 # 4 $ 5 % 6 ^ 7 & 8 * 9 ( 0 ).
    (0x31, 0x1e),
    (0x21, 0x1e),
    (0x32, 0x1f),
    (0x40, 0x1f),
    (0x33, 0x20),
    (0x23, 0x20),
    (0x34, 0x21),
    (0x24, 0x21),
    (0x35, 0x22),
    (0x25, 0x22),
    (0x36, 0x23),
    (0x5e, 0x23),
    (0x37, 0x24),
    (0x26, 0x24),
    (0x38, 0x25),
    (0x2a, 0x25),
    (0x39, 0x26),
    (0x28, 0x26),
    (0x30, 0x27),
    (0x29, 0x27),
    // Return, Escape, BackSpace, Tab, space.
    (0xff0d, 0x28),
    (0xff1b, 0x29),
    (0xff08, 0x2a),
    (0xff09, 0x2b),
    (0x20, 0x2c),
    // - _ = + [ { ] } \ | ; : ' " ` ~ , < . > / ?
    (0x2d, 0x2d),
    (0x5f, 0x2d),
    (0x3d, 0x2e),
    (0x2b, 0x2e),
    (0x5b, 0x2f),
    (0x7b, 0x2f),
    (0x5d, 0x30),
    (0x7d, 0x30),
    (0x5c, 0x31),
    (0x7c, 0x31),
    (0x3b, 0x33),
    (0x3a, 0x33),
    (0x27, 0x34),
    (0x22, 0x34),
    (0x60, 0x35),
    (0x7e, 0x35),
    (0x2c, 0x36),
    (0x3c, 0x36),
    (0x2e, 0x37),
    (0x3e, 0x37),
    (0x2f, 0x38),
    (0x3f, 0x38),
    // Caps_Lock, F1 to F12.
    (0xffe5, 0x39),
    (0xffbe, 0x3a),
    (0xffbf, 0x3b),
    (0xffc0, 0x3c),
    (0xffc1, 0x3d),
    (0xffc2, 0x3e),
    (0xffc3, 0x3f),
    (0xffc4, 0x40),
    (0xffc5, 0x41),
    (0xffc6, 0x42),
    (0xffc7, 0x43),
    (0xffc8, 0x44),
    (0xffc9, 0x45),
    // Print, Scroll_Lock, Pause, Insert, Home, Prior, Delete, End, Next, Right, Left, Down, Up.
    (0xff61, 0x46),
    (0xff14, 0x47),
    (0xff13, 0x48),
    (0xff63, 0x49),
    (0xff50, 0x4a),
    (0xff55, 0x4b),
    (0xffff, 0x4c),
    (0xff57, 0x4d),
    (0xff56, 0x4e),
    (0xff53, 0x4f),
    (0xff51, 0x50),
    (0xff54, 0x51),
    (0xff52, 0x52),
    // Num_Lock, KP_Divide, KP_Multiply, KP_Subtract, KP_Add, KP_Enter, KP_1 to KP_9, KP_0, KP_Decimal; Menu.
    (0xff7f, 0x53),
    (0xffaf, 0x54),
    (0xffaa, 0x55),
    (0xffad, 0x56),
    (0xffab, 0x57),
    (0xff8d, 0x58),
    (0xffb1, 0x59),
    (0xffb2, 0x5a),
    (0xffb3, 0x5b),
    (0xffb4, 0x5c),
    (0xffb5, 0x5d),
    (0xffb6, 0x5e),
    (0xffb7, 0x5f),
    (0xffb8, 0x60),
    (0xffb9, 0x61),
    (0xffb0, 0x62),
    (0xffae, 0x63),
    (0xff67, 0x65),
    // Control_L, Shift_L, Alt_L, Super_L, Control_R, Shift_R, Alt_R, Super_R.
    (0xffe3, 0xe0),
    (0xffe1, 0xe1),
    (0xffe9, 0xe2),
    (0xffeb, 0xe3),
    (0xffe4, 0xe4),
    (0xffe2, 0xe5),
    (0xffea, 0xe6),
    (0xffec, 0xe7),
];

/// A script with [`US_KEYMAP`] as ast2100.js writes its Keymap: `this.Keymap=[[97,4],[65,4],...]];`, in decimal.
pub fn ast2100_js() -> String {
    let pairs: Vec<String> = US_KEYMAP.iter().map(|(keysym, usage)| format!("[{keysym},{usage}]")).collect();
    format!("function Ast2100(){{this.Keymap=[{}];}}\n", pairs.join(","))
}

enum Tree {
    File(Vec<u8>),
    Directory(BTreeMap<String, Tree>),
}

fn insert(directory: &mut BTreeMap<String, Tree>, path: &str, content: &[u8]) {
    match path.split_once('/') {
        Some((name, rest)) => {
            let entry = directory.entry(name.to_string()).or_insert_with(|| Tree::Directory(BTreeMap::new()));
            let Tree::Directory(entries) = entry else {
                panic!("{name} is both a file and a directory");
            };
            insert(entries, rest, content);
        }
        None => {
            directory.insert(path.to_string(), Tree::File(content.to_vec()));
        }
    }
}

/// An inode, packed here by hand: mode, then size, then the name's length in words and the offset in words.
fn inode(mode: u32, size: usize, namelen: u32, offset: usize) -> [u8; 12] {
    assert!(size < 1 << 24 && offset.is_multiple_of(4));
    let mut bytes = [0; 12];
    bytes[0..4].copy_from_slice(&mode.to_le_bytes());
    bytes[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    bytes[8..12].copy_from_slice(&(namelen | ((offset as u32 / 4) << 6)).to_le_bytes());
    bytes
}

fn namelen_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at + 8..at + 12].try_into().expect("4 bytes")) & 0x3F
}

/// A cramfs holding `files`, by path ("/novnc/include/keyboard.js"), as mkcramfs 1.1 lays one out: the superblock with
/// `edition` in it; each directory's entries, sorted by name, the root's first and then the others' in the order their
/// directories were met; then each file's data, its pointers and its pages each compressed alone with zlib's fastest,
/// padded to 4, files the same sharing one copy and empty ones none; then zeros to a whole 4 KiB page, and the CRC-32.
pub fn cramfs(files: &[(&str, &[u8])], edition: u32) -> Vec<u8> {
    let mut root = BTreeMap::new();
    for (path, content) in files {
        insert(&mut root, path.trim_start_matches('/'), content);
    }
    let mut out = vec![0u8; 76];
    let mut nodes = 1u32;
    let mut queue: VecDeque<(usize, &BTreeMap<String, Tree>)> = VecDeque::from([(64, &root)]);
    let mut data: Vec<(usize, &[u8])> = Vec::new();
    while let Some((at, entries)) = queue.pop_front() {
        let start = out.len();
        for (name, tree) in entries {
            let here = out.len();
            let namelen = name.len().div_ceil(4);
            let (mode, size) = match tree {
                Tree::File(content) => (0o100644, content.len()),
                Tree::Directory(_) => (0o040755, 0),
            };
            out.extend_from_slice(&inode(mode, size, namelen as u32, 0));
            out.extend_from_slice(name.as_bytes());
            out.resize(here + 12 + namelen * 4, 0);
            nodes += 1;
            match tree {
                Tree::File(content) => data.push((here, content)),
                Tree::Directory(entries) => queue.push_back((here, entries)),
            }
        }
        let length = out.len() - start;
        let namelen = namelen_at(&out, at);
        out[at..at + 12].copy_from_slice(&inode(0o040755, length, namelen, if length == 0 { 0 } else { start }));
    }
    let mut blocks = 0u32;
    let mut written: HashMap<&[u8], usize> = HashMap::new();
    for (at, content) in data {
        if content.is_empty() {
            continue;
        }
        let start = match written.get(content) {
            Some(&start) => start,
            None => {
                let start = out.len();
                let pages: Vec<&[u8]> = content.chunks(4096).collect();
                out.resize(start + 4 * pages.len(), 0);
                for (number, page) in pages.iter().enumerate() {
                    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::fast());
                    encoder.write_all(page).expect("compressing in memory");
                    out.extend_from_slice(&encoder.finish().expect("compressing in memory"));
                    let end = out.len() as u32;
                    out[start + 4 * number..start + 4 * number + 4].copy_from_slice(&end.to_le_bytes());
                }
                out.resize(out.len().next_multiple_of(4), 0);
                blocks += pages.len() as u32;
                written.insert(content, start);
                start
            }
        };
        let namelen = namelen_at(&out, at);
        out[at..at + 12].copy_from_slice(&inode(0o100644, content.len(), namelen, start));
    }
    out.resize(out.len().next_multiple_of(4096), 0);
    let size = out.len() as u32;
    let superblock: [(usize, u32); 7] =
        [(0, 0x28cd_3d45), (4, size), (8, 3), (12, 0), (36, edition), (40, blocks), (44, nodes)];
    for (at, value) in superblock {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    out[16..32].copy_from_slice(b"Compressed ROMFS");
    out[48..58].copy_from_slice(b"Compressed");
    let crc = crate::crc32(&out);
    out[32..36].copy_from_slice(&crc.to_le_bytes());
    out
}

/// A kernel, decompressed, with an MTD partition table of `partitions` compiled in as 2.6.28 compiles one: their names,
/// then a `struct mtd_partition` of six words for each, its pointers as the kernel sees them, its first byte at
/// 0xc0008000.
pub fn kernel(partitions: &[(&str, u32, u32)]) -> Vec<u8> {
    const BASE: u32 = 0xC000_8000;
    let mut image: Vec<u8> = (0..0x400u32).map(|at| b'A' + (at % 7) as u8).collect();
    let mut pointers = Vec::new();
    for (name, _, _) in partitions {
        pointers.push(BASE + image.len() as u32);
        image.extend_from_slice(name.as_bytes());
        image.push(0);
    }
    image.resize(image.len().next_multiple_of(4), 0);
    for ((_, offset, size), pointer) in partitions.iter().zip(pointers) {
        for word in [pointer, *size, *offset, 0, 0, 0] {
            image.extend_from_slice(&word.to_le_bytes());
        }
    }
    image.extend((0..0x100u32).map(|at| b'a' + (at % 5) as u8));
    image
}

/// `kernel`, gzip'd, as a U-Boot uImage loading at 0x40008000, as 3.90's does.
pub fn uimage(kernel: &[u8]) -> Vec<u8> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(kernel).expect("compressing in memory");
    let data = gzip.finish().expect("compressing in memory");
    let mut header = vec![0u8; 64];
    let words: [(usize, u32); 6] = [
        (0, 0x2705_1956),
        (8, 0x5f11_693c),
        (12, data.len() as u32),
        (16, 0x4000_8000),
        (20, 0x4000_8000),
        (24, crate::crc32(&data)),
    ];
    for (at, value) in words {
        header[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    header[28..32].copy_from_slice(&[5, 2, 2, 1]);
    header[32..40].copy_from_slice(b"21400000");
    let crc = crate::crc32(&header);
    header[4..8].copy_from_slice(&crc.to_be_bytes());
    header.extend_from_slice(&data);
    header
}

/// `count` bytes that don't compress, the same at every call.
pub fn noise(count: usize, seed: u32) -> Vec<u8> {
    let mut state = seed | 1;
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

/// The first cramfs `build(edition)` makes, from edition 0 on, whose CRC-32 as the index takes it, `crc` of it, has 8
/// hex digits, as the footer's reading wants ([`Footer::info`]).
fn tuned(build: impl Fn(u32) -> Vec<u8>, crc: impl Fn(&[u8]) -> u32) -> Vec<u8> {
    (0..64).map(build).find(|fs| crc(fs) >= 0x1000_0000).expect("an edition in 64 gives a CRC-32 of 8 hex digits")
}

/// The library every update goes through, where 3.90's root filesystem has it.
pub const LIBRARY: &str = "/lib/libipmi.so";

/// A library laid out as 3.90's libipmi.so in what [`library::held`] reads and changes: an ELF file's header, the
/// program headers of its code and its data, and `erase_Symbol` called before the first erase; zeros else.
pub fn library() -> Vec<u8> {
    const DATA: u32 = 0x1000;
    let (code, data) = (library::CODE_AT as u32, library::DATA_AT as u32);
    let mut file = vec![0; library::DATA_AT + DATA as usize];
    file[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    // The header: where the program headers begin, right after it; their size, 32; and how many they are, 2. Then each:
    // to be loaded, its place in the file, its address twice, its length in the file and in memory, and its flags.
    let words: [(usize, &[u32]); 4] = [
        (28, &[52]),
        (40, &[52 | 32 << 16, 2]),
        (52, &[1, 0, 0, 0, code, code, 5]),
        (84, &[1, data, data + 0x8000, data + 0x8000, DATA, DATA, 6]),
    ];
    for (at, words) in words {
        for (word, at) in words.iter().zip((at..).step_by(4)) {
            file[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    let call = library::call(library::FIRST_ERASE_AT, library::ERASE);
    file[library::FIRST_ERASE_AT..library::FIRST_ERASE_AT + 4].copy_from_slice(&call);
    file
}

/// A 32 MiB image laid out as 3.90's, its web filesystem holding `web`: U-Boot at 0, erased after; the nvram's zeros;
/// a root cramfs at 0x400000, [`library`] in it, and the kernel's uImage at 0x1400000, each erased after; the web cramfs
/// at 0x1700000, ATEN's footer right after it, erased after that; zeros from 0x1f40000, and the index at 0x1fc0000. Each
/// cramfs holds a MiB of noise too, so its length has the six hex digits the footer's reading wants, and the edition
/// that gives it a CRC-32 of eight.
pub fn image(web: &[(&str, &[u8])]) -> Vec<u8> {
    let mut image = vec![0xFF; SIZE];
    let uboot = noise(0x1_0000, 1);
    image[..uboot.len()].copy_from_slice(&uboot);
    image[0x10_0000..0x40_0000].fill(0);
    image[0x1F4_0000..].fill(0);

    let (root_noise, library) = (noise(0x10_0000, 2), library());
    let files: [(&str, &[u8]); 3] =
        [("/etc/version", b"3.90\n"), (LIBRARY, &library), ("/usr/local/noise", &root_noise)];
    let root = tuned(|edition| cramfs(&files, edition), crate::crc32);
    let kernel = uimage(&kernel(&PARTITIONS));
    let web_noise = noise(0x10_0000, 3);
    let mut files: Vec<(&str, &[u8])> = web.to_vec();
    files.push(("/noise", &web_noise));
    let covered = |fs: &[u8]| {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(fs);
        hasher.update(b"ATENs_FW\x03\x90");
        hasher.finalize()
    };
    let web_fs = tuned(|edition| cramfs(&files, edition), covered);

    image[0x40_0000..0x40_0000 + root.len()].copy_from_slice(&root);
    image[0x140_0000..0x140_0000 + kernel.len()].copy_from_slice(&kernel);
    image[0x170_0000..0x170_0000 + web_fs.len()].copy_from_slice(&web_fs);
    let entry = |start: u32, bytes: &[u8], crc: u32, name: &str| Entry {
        start,
        length: bytes.len() as u32,
        crc,
        name: name.to_string(),
    };
    let mut web_entry = entry(0x170_0000, &web_fs, covered(&web_fs), image::WEBFS);
    web_entry.length += image::FOOTER_COVERED as u32;
    let index = Index {
        entries: vec![
            entry(0, &uboot, crate::crc32(&uboot), image::UBOOT),
            entry(0x40_0000, &root, crate::crc32(&root), image::ROOTFS),
            entry(0x140_0000, &kernel, crate::crc32(&kernel), image::KERNEL),
            web_entry.clone(),
        ],
    };
    let footer = Footer {
        major: 3,
        minor: 0x90,
        rootfs: Footer::info(index.entries[1].crc, index.entries[1].length).expect("tuned"),
        webfs: Footer::info(web_entry.crc, web_entry.length).expect("tuned"),
    };
    let footer_at = 0x170_0000 + web_fs.len();
    image[footer_at..footer_at + image::FOOTER].copy_from_slice(&footer.bytes());
    let text = index.text();
    image[INDEX_AT..INDEX_AT + text.len()].copy_from_slice(&text);
    image
}

/// A zip holding `bytes` as `name`, deflated, as Supermicro's holds its image.
pub fn zip(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut deflate = flate2::write::DeflateEncoder::new(Vec::new(), Compression::fast());
    deflate.write_all(bytes).expect("compressing in memory");
    let data = deflate.finish().expect("compressing in memory");
    let crc = crate::crc32(bytes);
    let mut zip = Vec::new();
    zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    for half in [20u16, 0, 8, 0, 0] {
        zip.extend_from_slice(&half.to_le_bytes());
    }
    for word in [crc, data.len() as u32, bytes.len() as u32] {
        zip.extend_from_slice(&word.to_le_bytes());
    }
    zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(name.as_bytes());
    zip.extend_from_slice(&data);
    let central = zip.len();
    zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    for half in [20u16, 20, 0, 8, 0, 0] {
        zip.extend_from_slice(&half.to_le_bytes());
    }
    for word in [crc, data.len() as u32, bytes.len() as u32] {
        zip.extend_from_slice(&word.to_le_bytes());
    }
    for half in [name.len() as u16, 0, 0, 0, 0] {
        zip.extend_from_slice(&half.to_le_bytes());
    }
    for word in [0u32, 0] {
        zip.extend_from_slice(&word.to_le_bytes());
    }
    zip.extend_from_slice(name.as_bytes());
    let size = zip.len() - central;
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    for half in [0u16, 0, 1, 1] {
        zip.extend_from_slice(&half.to_le_bytes());
    }
    for word in [size as u32, central as u32] {
        zip.extend_from_slice(&word.to_le_bytes());
    }
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

/// The synthetic iKVM page, before the patch and after: Bootstrap's container around the console, then our own.
pub const PAGE: &str = "<body style=\"margin: 0px;\">\n<div class=\"container\">\n<canvas id=\"noVNC_canvas\"></canvas>\n</div>\n<input type=\"hidden\" id=\"entry_value\" value=\"$(SID)\">\n</body>\n";
pub const PAGE_PATCHED: &str = "<body style=\"margin: 0px;\">\n<div id=\"ikvm_window\">\n<canvas id=\"noVNC_canvas\"></canvas>\n</div>\n<input type=\"hidden\" id=\"entry_value\" value=\"$(SID)\">\n</body>\n";
/// The diff from [`PAGE`] to [`PAGE_PATCHED`], as `diff -U1` writes it.
pub const PAGE_DIFF: &str = "--- a/page/man_ikvm_html5_bootstrap.www\n+++ b/page/man_ikvm_html5_bootstrap.www\n@@ -1,3 +1,3 @@\n <body style=\"margin: 0px;\">\n-<div class=\"container\">\n+<div id=\"ikvm_window\">\n <canvas id=\"noVNC_canvas\"></canvas>\n";
/// The diff an earlier version, 0.0.1, made of [`PAGE`], and the page it gave: with a line more than the patch's.
pub const PAGE_EARLIER_DIFF: &str = "--- a/page/man_ikvm_html5_bootstrap.www\n+++ b/page/man_ikvm_html5_bootstrap.www\n@@ -1,3 +1,4 @@\n <body style=\"margin: 0px;\">\n-<div class=\"container\">\n+<!-- no container -->\n+<div>\n <canvas id=\"noVNC_canvas\"></canvas>\n";
pub const PAGE_EARLIER: &str = "<body style=\"margin: 0px;\">\n<!-- no container -->\n<div>\n<canvas id=\"noVNC_canvas\"></canvas>\n</div>\n<input type=\"hidden\" id=\"entry_value\" value=\"$(SID)\">\n</body>\n";
/// The synthetic keyboard script before the patch; its patch adds the real patch's table after its first line.
pub const KEYBOARD: &str = "var kbdUtil = (function() {\n    \"use strict\";\n    return {};\n})();\n";

/// A diff of the file `path` that adds `text`, whole lines each with its newline, after the line `after` (1-based) of
/// `file`, that line its context: as `diff -U1` writes an insertion, less the context after it.
pub fn insertion(path: &str, file: &str, after: usize, text: &str) -> String {
    let line = file.lines().nth(after - 1).expect("the file has the line to insert after");
    let added: String = text.lines().map(|line| format!("+{line}\n")).collect();
    format!("--- a/{path}\n+++ b/{path}\n@@ -{after},1 +{after},{} @@\n {line}\n{added}", text.lines().count() + 1)
}

/// A stand-in for a file of the vendor's, on which `diffs`, all of that file, apply as they do to it: the lines they
/// keep and remove, each on its own line number, and `scaffold` around them, text of our own, a piece of it for each
/// stretch of lines the diffs say nothing of, in order, filled up with empty lines. A line of the scaffold that starts
/// with `@@` ends a piece: the diffs' lines go there.
///
/// So a test runs the very lines of the patch, with none of the vendor's but the few the diffs carry.
pub fn stand_in(diffs: &[Diff], scaffold: &str) -> String {
    let mut carried: BTreeMap<usize, &str> = BTreeMap::new();
    for hunk in diffs.iter().flat_map(|diff| &diff.hunks) {
        let olds = hunk.lines.iter().filter_map(|line| match line {
            Line::Context(text) | Line::Removed(text) => Some(text.as_str()),
            Line::Added(_) => None,
        });
        for (number, text) in (hunk.old_start..).zip(olds) {
            let other = carried.insert(number, text);
            assert!(other.is_none_or(|other| other == text), "line {number} is another in another of the diffs");
        }
    }
    let mut pieces = vec![Vec::new()];
    for line in scaffold.lines() {
        if line.starts_with("@@") {
            pieces.push(Vec::new());
        } else {
            pieces.last_mut().expect("a piece").push(line);
        }
    }
    let mut pieces = pieces.into_iter();
    let mut file: Vec<&str> = Vec::new();
    for (&number, text) in &carried {
        if file.len() + 1 < number {
            let piece = pieces.next().expect("a piece of the scaffold for each stretch between the diffs' lines");
            file.extend(piece);
            assert!(
                file.len() < number,
                "the scaffold's piece before line {number} is {} too long",
                file.len() + 1 - number
            );
            file.resize(number - 1, "");
        }
        file.push(text);
    }
    file.extend(pieces.next().expect("a last piece, after the diffs' lines"));
    assert!(pieces.next().is_none(), "the scaffold has more pieces than there are stretches between the diffs' lines");
    file.join("\n") + "\n"
}

/// `template`, a page's, as the BMC serves it: each `$(TAG)` filled in as its CGI fills it, a value of one line each, the
/// session's for `$(SID)`; and its CSRF script put before `</body>`, as the CGI puts it.
pub fn as_served(template: &str) -> String {
    let mut page = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("$(") {
        let end = start + rest[start..].find(')').expect("a tag's end");
        page.push_str(&rest[..start]);
        page.push_str(match &rest[start + 2..end] {
            "SID" => "c2Vzc2lvbi12YWx1ZQ==",
            "TAG_DISABLE_VM_ACK" => "dropdown",
            _ => "",
        });
        rest = &rest[end + 1..];
    }
    page.push_str(rest);
    page.replace("</body>", "<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"a-csrf-token\");</script></body>")
}

/// The real patch's key table, and the function and exports around it: every line X10_390's diff adds to keyboard.js.
pub fn keyboard_added() -> String {
    let keyboard =
        X10_390.patches.iter().find(|patch| patch.path == X10_390.keyboard).expect("3.90's patch changes keyboard.js");
    keyboard.parsed().expect("3.90's keyboard.js diff parses").added()
}

/// The files of the synthetic web filesystem: the iKVM viewer's three the patch touches or reads, with a US keyboard's
/// Keymap ([`ast2100_js`]); a stylesheet; two files the same, which share one copy; an empty one; and a page of 6 KiB,
/// two blocks.
pub fn web_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("/novnc/include/keyboard.js", KEYBOARD.as_bytes().to_vec()),
        ("/novnc/include/ast2100.js", ast2100_js().into_bytes()),
        ("/page/man_ikvm_html5_bootstrap.www", PAGE.as_bytes().to_vec()),
        ("/css/bootstrap.css", b".container { width: 1170px; }\n".to_vec()),
        ("/js/one.js", b"var same = 1;\n".to_vec()),
        ("/js/two.js", b"var same = 1;\n".to_vec()),
        ("/js/empty.js", Vec::new()),
        ("/page/long.www", "<p>a long page</p>\n".repeat(330).into_bytes()),
    ]
}

/// The synthetic image: [`image`] with [`web_files`].
pub fn web_image() -> Vec<u8> {
    let files = web_files();
    let borrowed: Vec<(&str, &[u8])> = files.iter().map(|(path, bytes)| (*path, bytes.as_slice())).collect();
    image(&borrowed)
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// `diff` of `original`, as a [`Patch`] of `path`: its two SHA-256s those of `original` and of the diff applied to it.
pub fn patch_of(path: &'static str, original: &str, diff: String, what: &'static str) -> Patch {
    let diff = leak(diff);
    let patched = crate::diff::Diff::parse(diff)
        .expect("the test's diff parses")
        .apply(original)
        .expect("the test's diff applies");
    Patch {
        path,
        original: leak(crate::sha256(original.as_bytes())),
        diff,
        patched: leak(crate::sha256(patched.as_bytes())),
        earlier: &[],
        what,
    }
}

/// The synthetic keyboard script as the synthetic firmware's patch makes it: [`KEYBOARD`] with [`keyboard_added`] after
/// its second line.
pub fn keyboard_patched() -> String {
    crate::diff::Diff::parse(&insertion("novnc/include/keyboard.js", KEYBOARD, 2, &keyboard_added()))
        .unwrap()
        .apply(KEYBOARD)
        .unwrap()
}

/// A firmware for `bin`, the synthetic image, held in `zip`: its patch adds the real key table to the synthetic
/// keyboard script ([`keyboard_patched`]) and takes the page's container away ([`PAGE_DIFF`]), as an earlier version did
/// another way ([`PAGE_EARLIER_DIFF`]), each original known by its SHA-256 as 3.90's are, and each result by its SHA-256
/// too.
pub fn firmware(bin: &[u8], zip: &[u8]) -> Firmware {
    let earlier =
        Earlier { version: "0.0.1", diff: PAGE_EARLIER_DIFF, patched: leak(crate::sha256(PAGE_EARLIER.as_bytes())) };
    let patches: Vec<Patch> = vec![
        patch_of(
            "/novnc/include/keyboard.js",
            KEYBOARD,
            insertion("novnc/include/keyboard.js", KEYBOARD, 2, &keyboard_added()),
            "the key table",
        ),
        Patch {
            earlier: Box::leak(Box::new([earlier])),
            ..patch_of(
                "/page/man_ikvm_html5_bootstrap.www",
                PAGE,
                PAGE_DIFF.to_string(),
                "the page without its container",
            )
        },
    ];
    let changes = vec![Change {
        path: LIBRARY,
        original: leak(crate::sha256(&library())),
        changed: leak(crate::sha256(&library::held(&library()).expect("laid out as 3.90's"))),
        change: library::held,
        what: "the system held before an erase",
    }];
    Firmware {
        name: "a test firmware laid out as 3.90",
        zip_url: "https://example.com/test.zip",
        zip_sha256: leak(crate::sha256(zip)),
        bin_name: "TEST.bin",
        bin_sha256: leak(crate::sha256(bin)),
        out_name: "TEST_ikvm-fix.bin",
        report_name: "TEST_ikvm-fix.txt",
        keyboard: "/novnc/include/keyboard.js",
        keymap: "/novnc/include/ast2100.js",
        patches: Box::leak(patches.into_boxed_slice()),
        changes: Box::leak(changes.into_boxed_slice()),
    }
}
