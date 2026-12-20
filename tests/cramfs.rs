//! cramfs (src/cramfs.rs) on filesystems laid out as mkcramfs 1.1 lays them out (src/testing.rs): read whole and
//! checked, written again the same bytes with nothing replaced, and with a file replaced, every other file's compressed
//! blocks kept byte for byte; and what it refuses.

use std::collections::BTreeMap;

use x10_ikvm_fix::cramfs::{Cramfs, PAGE, crc_of};
use x10_ikvm_fix::testing::{cramfs, noise};

fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("/index.html", b"<html>home</html>\n".to_vec()),
        ("/novnc/include/keyboard.js", "var kbdUtil = {};\n".repeat(400).into_bytes()),
        ("/novnc/include/input.js", b"var Keyboard;\n".to_vec()),
        ("/js/one.js", b"var same = 1;\n".to_vec()),
        ("/js/two.js", b"var same = 1;\n".to_vec()),
        ("/js/empty.js", Vec::new()),
        ("/res/noise.bin", noise(3 * PAGE + 100, 7)),
    ]
}

fn built() -> Vec<u8> {
    let files = files();
    let borrowed: Vec<(&str, &[u8])> = files.iter().map(|(path, bytes)| (*path, bytes.as_slice())).collect();
    cramfs(&borrowed, 0)
}

/// `bytes` with its superblock's CRC-32 made right again, after a change a test makes on purpose.
fn recrc(bytes: &mut [u8]) {
    let crc = crc_of(bytes);
    bytes[32..36].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn every_file_reads_back_as_written_and_files_the_same_share_one_copy() {
    let bytes = built();
    let fs = Cramfs::parse(&bytes).unwrap();
    for (path, content) in files() {
        assert_eq!(fs.read(path).unwrap(), content, "{path}");
    }
    let one = fs.find("/js/one.js").unwrap();
    let two = fs.find("/js/two.js").unwrap();
    assert_eq!(fs.chunk_of(one), fs.chunk_of(two), "one copy for two files the same");
    assert_eq!(fs.chunk_of(fs.find("/js/empty.js").unwrap()), None, "an empty file has no data");
    let paths: Vec<&str> = fs.files().iter().map(|node| node.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/index.html",
            "/js/empty.js",
            "/js/one.js",
            "/js/two.js",
            "/novnc/include/input.js",
            "/novnc/include/keyboard.js",
            "/res/noise.bin"
        ]
    );
    assert_eq!(fs.files as usize, fs.nodes.len(), "the root, 4 directories and 7 files");
    assert_eq!(fs.nodes.len(), 12);
}

#[test]
fn a_repack_with_nothing_replaced_is_the_same_bytes() {
    let bytes = built();
    let fs = Cramfs::parse(&bytes).unwrap();
    for level in 1..=9 {
        assert!(fs.rebuild(&BTreeMap::new(), level).unwrap() == bytes, "level {level}");
    }
}

#[test]
fn a_file_replaced_reads_back_and_every_other_file_keeps_its_compressed_blocks() {
    let bytes = built();
    let fs = Cramfs::parse(&bytes).unwrap();
    let longer = "var kbdUtil = { usKeysymForCode: null };\n".repeat(700).into_bytes();
    let replacements = BTreeMap::from([("/novnc/include/keyboard.js".to_string(), longer.clone())]);
    let rebuilt = fs.rebuild(&replacements, 9).unwrap();
    let after = Cramfs::parse(&rebuilt).unwrap();
    assert_eq!(after.read("/novnc/include/keyboard.js").unwrap(), longer);
    assert_eq!(after.crc, crc_of(&rebuilt), "the CRC-32 made anew");
    assert_eq!(after.blocks, fs.blocks - 2 + longer.len().div_ceil(PAGE) as u32, "keyboard.js had 2 blocks");
    for (path, content) in files().into_iter().filter(|(path, _)| *path != "/novnc/include/keyboard.js") {
        assert_eq!(after.read(path).unwrap(), content, "{path}");
        let (Some(was), Some(now)) = (fs.chunk_of(fs.find(path).unwrap()), after.chunk_of(after.find(path).unwrap()))
        else {
            continue;
        };
        let blocks = |cramfs: &Cramfs, chunk: usize| -> Vec<Vec<u8>> {
            cramfs.chunks[chunk].blocks().into_iter().map(|block| cramfs.bytes[block].to_vec()).collect()
        };
        assert_eq!(blocks(&fs, was), blocks(&after, now), "{path}'s compressed blocks");
    }
    assert_eq!(after.directories_end, fs.directories_end, "the directories stay where they were");
}

#[test]
fn a_file_that_shares_its_data_or_isnt_there_or_would_be_empty_is_refused() {
    let bytes = built();
    let fs = Cramfs::parse(&bytes).unwrap();
    for (path, content, said) in [
        (
            "/js/one.js",
            b"var same = 2;\n".to_vec(),
            "/js/one.js shares its data with {\"/js/two.js\"}, the same file: replace them together",
        ),
        ("/js/missing.js", b"x".to_vec(), "the filesystem has no /js/missing.js"),
        ("/novnc/include/input.js", Vec::new(), "/novnc/include/input.js would be 0 bytes: cramfs takes 1 to 16777215"),
        ("/js/empty.js", b"x".to_vec(), "/js/empty.js is empty, so has no data to replace"),
        ("/novnc", b"x".to_vec(), "/novnc isn't a regular file"),
    ] {
        let replacements = BTreeMap::from([(path.to_string(), content)]);
        assert_eq!(fs.rebuild(&replacements, 9).unwrap_err().to_string(), said);
    }
}

#[test]
fn a_cramfs_whose_crc_or_layout_is_off_is_refused() {
    let bytes = built();
    let fs = Cramfs::parse(&bytes).unwrap();

    let mut crc = bytes.clone();
    crc[fs.directories_end] ^= 1;
    assert!(Cramfs::parse(&crc).unwrap_err().to_string().starts_with("its CRC-32 is "), "a byte changed");

    // A byte in the zeros after the data, its CRC-32 made right: unaccounted for.
    let mut tail = bytes.clone();
    tail[fs.data_end + 1] = 0xAA;
    recrc(&mut tail);
    assert_eq!(
        Cramfs::parse(&tail).unwrap_err().to_string(),
        format!("its bytes from the files' data's end, {}, to its end aren't zeros", fs.data_end)
    );

    // A block with a byte after its zlib stream.
    let first = &fs.chunks[0];
    let mut block = bytes.clone();
    let end = first.ends[0];
    block[first.start..first.start + 4].copy_from_slice(&(end as u32 + 1).to_le_bytes());
    recrc(&mut block);
    assert!(format!("{:#}", Cramfs::parse(&block).unwrap_err()).contains("isn't one zlib stream"));

    // Flags for holes, which mkcramfs 1.1 doesn't set.
    let mut flags = bytes.clone();
    flags[8] |= 1;
    flags[9] |= 1;
    recrc(&mut flags);
    assert!(Cramfs::parse(&flags).unwrap_err().to_string().starts_with("its flags are 0x103"));

    // The superblock counting a block too many.
    let mut blocks = bytes.clone();
    let counted = u32::from_le_bytes(blocks[40..44].try_into().unwrap());
    blocks[40..44].copy_from_slice(&(counted + 1).to_le_bytes());
    recrc(&mut blocks);
    assert_eq!(
        Cramfs::parse(&blocks).unwrap_err().to_string(),
        format!("its superblock counts {} blocks, and its files' data has {counted}", counted + 1)
    );

    assert!(Cramfs::parse(&bytes[..bytes.len() - PAGE]).unwrap_err().to_string().starts_with("its superblock gives"));
    assert!(Cramfs::parse(&[0; 76]).unwrap_err().to_string().starts_with("no cramfs here"));
}
