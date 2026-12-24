//! The image (src/image.rs, src/kernel.rs, src/zip.rs) on images laid out as 3.90's (src/testing.rs): its index, its
//! footer and its kernel's partition table read and checked, a repack with no change the same bytes, both filesystems
//! rebuilt in their partitions and bounded by them, and Supermicro's zip read.

use std::collections::BTreeMap;

use x10_ikvm_fix::image::{self, Entry, Files, Footer, INDEX_AT, Image, Index, Levels};
use x10_ikvm_fix::kernel::{self, Partition};
use x10_ikvm_fix::testing::{self, PARTITIONS};

#[test]
fn an_image_laid_out_as_390_reads_whole_and_its_map_says_where_everything_is() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();
    let expected: Vec<Partition> = PARTITIONS
        .iter()
        .map(|(name, offset, size)| Partition { name: name.to_string(), offset: *offset, size: *size })
        .collect();
    assert_eq!(image.partitions, expected, "the kernel's own table");
    let names: Vec<&str> = image.index.entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["u-boot.bin", "out_rootfs_img.bin", "out_kernel.bin", "out_webfs_img.bin"]);
    assert_eq!(image.footer_at, 0x170_0000 + image.web.bytes.len());
    assert_eq!((image.footer.major, image.footer.minor), (3, 0x90));
    let map = image.map();
    assert_eq!(
        map[0],
        format!(
            "0x0000000-0x0100000 bootloader: u-boot.bin, 0x10000 bytes, CRC-32 {:08x}; then erased (0xff)",
            image.index.entries[0].crc
        )
    );
    assert_eq!(map[1], "0x0100000-0x0400000 nvram: zeros");
    assert!(map[4].starts_with("0x1700000-0x1f40000 webpage: out_webfs_img.bin, a cramfs of "), "{}", map[4]);
    assert_eq!(map[5], "0x1f40000-0x1fc0000 (no partition): zeros");
    assert!(map[6].starts_with("0x1fc0000-0x1fd0000 uboot_env: the index, "), "{}", map[6]);
    assert_eq!(map[7], "0x1fd0000-0x2000000 (no partition): zeros");
    assert_eq!(image.web.read("/novnc/include/keyboard.js").unwrap(), testing::KEYBOARD.as_bytes());
}

#[test]
fn a_repack_with_no_change_is_the_same_image() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();
    let (same, levels) = image.rebuild(&Files::default()).unwrap();
    assert_eq!(levels, Levels { root: 9, web: 9 });
    assert!(same == bytes);
}

#[test]
fn a_rebuilt_image_moves_its_footer_and_index_entry_with_its_web_filesystem_and_reads_whole() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();
    let longer = testing::noise(5000, 11);
    let web = BTreeMap::from([("/page/long.www".to_string(), longer.clone())]);
    let (rebuilt, levels) = image.rebuild(&Files { web, ..Files::default() }).unwrap();
    let after = Image::parse(&rebuilt).unwrap();
    assert!((1..=9).contains(&levels.web));
    assert_eq!(after.web.read("/page/long.www").unwrap(), longer);
    assert_eq!(after.footer_at, 0x170_0000 + after.web.bytes.len());
    let entry = after.index.get(image::WEBFS).unwrap();
    assert_eq!(entry.length as usize, after.web.bytes.len() + 10);
    assert_eq!(after.footer.webfs, Footer::info(entry.crc, entry.length).unwrap());
    assert_eq!(&rebuilt[..0x170_0000], &bytes[..0x170_0000], "everything before the web filesystem the same");
}

#[test]
fn a_rebuilt_root_filesystem_starts_where_it_did_and_its_footer_and_index_entry_follow_it() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();
    // One longer than the file it replaces, and one shorter by more than a page.
    let (longer, shorter) = (testing::noise(9000, 13), testing::noise(0xF_C000, 14));
    for (path, file) in [("/etc/version", longer), ("/usr/local/noise", shorter)] {
        let root = BTreeMap::from([(path.to_string(), file.clone())]);
        let (rebuilt, _) = image.rebuild(&Files { root, ..Files::default() }).unwrap();
        let after = Image::parse(&rebuilt).unwrap();
        assert_eq!(after.root.read(path).unwrap(), file);
        assert_eq!(after.root.read(testing::LIBRARY).unwrap(), testing::library(), "the others as they were");
        let entry = after.index.get(image::ROOTFS).unwrap();
        assert_eq!((entry.start, entry.length as usize), (0x40_0000, after.root.bytes.len()));
        assert_eq!(after.footer.rootfs, Footer::info(entry.crc, entry.length).unwrap());
        assert_eq!(after.footer.webfs, image.footer.webfs);
        let root_end = 0x40_0000 + after.root.bytes.len();
        assert!(rebuilt[root_end..0x140_0000].iter().all(|&byte| byte == 0xFF), "erased after it");
        assert_eq!(&rebuilt[0x140_0000..0x170_0000], &bytes[0x140_0000..0x170_0000], "the kernel's partition the same");
        assert_eq!(after.web.bytes, image.web.bytes, "the web filesystem the same");
        assert_eq!(after.footer_at, image.footer_at);
    }
}

#[test]
fn a_filesystem_that_would_outgrow_its_partition_is_refused() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();
    let huge = |path: &str, size| BTreeMap::from([(path.to_string(), testing::noise(size, 12))]);
    let web = Files { web: huge("/page/long.www", 0x80_0000), ..Files::default() };
    let root = Files { root: huge("/etc/version", 0xF8_0000), ..Files::default() };
    for (files, said) in [
        (web, "outgrows its partition, 0x840000 bytes from 0x1700000, as the kernel's table gives it"),
        (root, "outgrows its partition, 0x1000000 bytes from 0x400000, as the kernel's table gives it"),
    ] {
        let error = image.rebuild(&files).unwrap_err().to_string();
        assert!(error.contains(said), "{error}");
    }
}

#[test]
fn the_index_reads_and_writes_as_the_image_holds_it() {
    let text = b"[img]: 0 1ecf8 b3e7a102 u-boot.bin[img]: 1700000 71a00a e79c6557 out_webfs_img.bin[end]\0\0";
    let mut area = vec![0u8; INDEX_AT];
    area.extend_from_slice(text);
    let index = Index::parse(&area).unwrap();
    assert_eq!(
        index.entries,
        [
            Entry { start: 0, length: 0x1ecf8, crc: 0xb3e7a102, name: "u-boot.bin".into() },
            Entry { start: 0x170_0000, length: 0x71a00a, crc: 0xe79c6557, name: "out_webfs_img.bin".into() }
        ]
    );
    assert_eq!(index.text(), text[..text.len() - 2]);
    assert_eq!(index.offset_of("out_webfs_img.bin").unwrap(), "[img]: 0 1ecf8 b3e7a102 u-boot.bin".len());

    for (bad, said) in [
        (&b"[img]: 0 01ecf8 b3e7a102 u-boot.bin[end]"[..], "\"01ecf8\" isn't written as %x writes it"),
        (b"[img]: 0 1ecf8 b3e7a10z u-boot.bin[end]", "\"b3e7a10z\" isn't a hex number"),
        (b"[nope]", "the index has neither [img]: nor [end] at 0x1fc0000"),
    ] {
        let mut area = vec![0u8; INDEX_AT];
        area.extend_from_slice(bad);
        let error = format!("{:#}", Index::parse(&area).unwrap_err());
        assert!(error.contains(said), "{error}");
    }
}

#[test]
fn the_footer_keeps_four_hex_digits_of_each_crc_and_length_and_refuses_the_ones_it_reads_two_ways() {
    // 3.90's own: rootfs 5e227b53 over 0xe8c000 bytes, webfs e79c6557 over 0x71a00a.
    assert_eq!(&Footer::info(0x5e22_7b53, 0xe8_c000).unwrap(), b"5e22e8c0");
    assert_eq!(&Footer::info(0xe79c_6557, 0x71_a00a).unwrap(), b"e79c71a0");
    assert!(Footer::info(0x0abc_1234, 0x71_a00a).unwrap_err().to_string().starts_with("a CRC-32 of 0abc1234"));
    assert!(Footer::info(0xe79c_6557, 0xf_ffff).is_err(), "five hex digits");
    assert!(Footer::info(0xe79c_6557, 0x100_0000).is_err(), "seven hex digits");
    let footer = Footer { major: 3, minor: 0x90, rootfs: *b"5e22e8c0", webfs: *b"e79c71a0" };
    let bytes = footer.bytes();
    assert_eq!(&bytes, b"ATENs_FW\x03\x905e22e8c0qe79c71a0\x17");
    assert_eq!(Footer::parse(&bytes).unwrap(), footer);
    let mut wrong = bytes;
    wrong[27] = 0;
    assert!(Footer::parse(&wrong).is_err());
}

#[test]
fn an_image_whose_crc_or_footer_is_off_is_refused() {
    let bytes = testing::web_image();
    let image = Image::parse(&bytes).unwrap();

    let mut crc = bytes.clone();
    crc[0x100] ^= 1;
    assert!(Image::parse(&crc).unwrap_err().to_string().starts_with("u-boot.bin has the CRC-32 "));

    let mut footer = bytes.clone();
    footer[image.footer_at + 19] = b'0';
    assert!(
        Image::parse(&footer).unwrap_err().to_string().starts_with("the footer keeps 0"),
        "the web filesystem's info changed"
    );

    let mut erased = bytes.clone();
    erased[0x1F3_FFFF] = 0;
    assert_eq!(
        Image::parse(&erased).unwrap_err().to_string(),
        "the web filesystem's partition isn't erased after the footer"
    );
    let mut erased = bytes.clone();
    erased[0x13F_FFFF] = 0;
    assert_eq!(Image::parse(&erased).unwrap_err().to_string(), "the root filesystem's partition isn't erased after it");

    assert!(Image::parse(&bytes[..bytes.len() - 1]).is_err());
}

#[test]
fn the_kernel_gives_its_partition_table_and_its_uimage_is_checked() {
    let uimage = testing::uimage(&testing::kernel(&PARTITIONS));
    let partitions = kernel::partitions(&uimage).unwrap();
    assert_eq!(kernel::named(&partitions, "webpage").unwrap().range(), 0x170_0000..0x1F4_0000);
    assert_eq!(
        kernel::named(&partitions, "nope").unwrap_err().to_string(),
        "the kernel's flash map has 0 partitions named nope, not one"
    );

    let mut broken = uimage.clone();
    broken[100] ^= 1;
    assert!(kernel::uimage(&broken).unwrap_err().to_string().starts_with("the uImage's data has the CRC-32 "));

    // Two tables in one kernel: which is the flash's can't be told.
    let mut twice = testing::kernel(&PARTITIONS);
    twice.extend(testing::kernel(&PARTITIONS));
    assert_eq!(
        kernel::table(&twice, 0xC000_8000).unwrap_err().to_string(),
        "the kernel has 2 runs that read as an MTD partition table, not one"
    );
}

#[test]
fn supermicros_zip_gives_its_image_checked_against_its_crc() {
    let bytes = testing::noise(70_000, 5);
    let zip = testing::zip("FIRMWARE.bin", &bytes);
    assert_eq!(x10_ikvm_fix::zip::read(&zip, "FIRMWARE.bin").unwrap(), bytes);
    let entries = x10_ikvm_fix::zip::entries(&zip).unwrap();
    assert_eq!((entries.len(), entries[0].method, entries[0].size as usize), (1, 8, bytes.len()));
    assert_eq!(
        x10_ikvm_fix::zip::read(&zip, "OTHER.bin").unwrap_err().to_string(),
        "the zip has 0 entries named OTHER.bin, not one"
    );
    let mut crc = zip.clone();
    let at = zip.len() - 22 - 46 - "FIRMWARE.bin".len() + 16;
    crc[at] ^= 1;
    assert!(x10_ikvm_fix::zip::read(&crc, "FIRMWARE.bin").unwrap_err().to_string().contains("has the CRC-32"));
    assert!(x10_ikvm_fix::zip::entries(b"not a zip at all, long enough").is_err());
}
