//! The BMC firmware image of Supermicro's X10 boards, as Supermicro ships it and the BMC's SPI flash holds it, read and
//! checked against 3.90 on 14 Dec 2026, every offset found in the image itself:
//!
//! - 32 MiB, the flash's size; the kernel's partition table ([`crate::kernel`]) says where each part is.
//! - **An index** at 0x1fc0000, the start of the partition the kernel calls uboot_env: text, one
//!   `[img]: START LENGTH CRC32 NAME` for each image, each number as `%x` writes it, with nothing between them, then
//!   `[end]`, then zeros. 3.90 lists four: u-boot.bin at 0, out_rootfs_img.bin at 0x400000 (a cramfs, mounted as /),
//!   out_kernel.bin at 0x1400000 (a uImage) and out_webfs_img.bin at 0x1700000, each at the start of its partition, each
//!   CRC-32 zlib's over its bytes. The nvram partition, the BMC's own settings, isn't listed: the image holds only zeros
//!   there.
//! - **The web filesystem**, a cramfs mounted at /web, holding the web interface's pages and scripts; its index entry's
//!   length is the cramfs's and 10 bytes more, the first 10 of the footer after it.
//! - **ATEN's footer** (version 3), right after that cramfs: `ATENs_FW`, the firmware's version, 3 and 0x90, then 8
//!   characters for the root filesystem, 0x71, 8 for the web filesystem, and 0x17. Each 8 are the first four hex digits
//!   of the image's CRC-32 and of its length, as the index writes them (devicenull's ipmi_firmware_tools read it so, and
//!   3.90's own footer matches it for both). After it, the partition is erased: 0xff to its end.
//!
//! The BMC's own update code (libipmi.so's UpdateMode.c, in the root filesystem) parses the same index, checks each
//! image's CRC-32 and finds the footer by its magic. Eclypsium found in 2018 that X10 boards took updates signed by no
//! one; 3.90's upload page also looks for a signature, and an X10DRG-Q running 3.90 took this project's patched image,
//! signed by no one, through that page on 14 Dec 2026.

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::cramfs::Cramfs;
use crate::kernel::{self, Partition, UImage};

/// The image's size, the flash's.
pub const SIZE: usize = kernel::FLASH as usize;
/// Where the index is, the start of the partition uboot_env.
pub const INDEX_AT: usize = 0x1FC_0000;
pub const FOOTER_MAGIC: &[u8; 8] = b"ATENs_FW";
/// The footer's length, in version 3.
pub const FOOTER: usize = 28;
/// Of the footer, the bytes the web filesystem's index entry covers: its magic and the firmware's version.
pub const FOOTER_COVERED: usize = 10;
const TAG_ROOT: u8 = 0x71;
const TAG_END: u8 = 0x17;

/// The index's images, in its order, each with the kernel's partition it starts.
pub const UBOOT: &str = "u-boot.bin";
pub const ROOTFS: &str = "out_rootfs_img.bin";
pub const KERNEL: &str = "out_kernel.bin";
pub const WEBFS: &str = "out_webfs_img.bin";
pub const IMAGES: [(&str, &str); 4] =
    [(UBOOT, "bootloader"), (ROOTFS, ROOT_PARTITION), (KERNEL, "kernel"), (WEBFS, WEB_PARTITION)];
/// The kernel's names for the two filesystems' partitions, and the index's.
pub const ROOT_PARTITION: &str = "rootFS";
pub const WEB_PARTITION: &str = "webpage";
pub const INDEX_PARTITION: &str = "uboot_env";

/// An image the index lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub start: u32,
    pub length: u32,
    pub crc: u32,
    pub name: String,
}

impl Entry {
    pub fn range(&self) -> Range<usize> {
        self.start as usize..self.start as usize + self.length as usize
    }

    /// As the index writes it.
    pub fn text(&self) -> String {
        format!("[img]: {:x} {:x} {:x} {}", self.start, self.length, self.crc, self.name)
    }
}

/// The index at [`INDEX_AT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub entries: Vec<Entry>,
}

/// A number of the index: lowercase hex, as `%x` writes it, up to `separator`; and how many bytes it took.
fn hex_field(text: &[u8], separator: u8) -> Result<(u32, usize)> {
    let length = text
        .iter()
        .take(9)
        .position(|&byte| byte == separator)
        .ok_or_else(|| anyhow!("a number that doesn't end in 8 digits"))?;
    let digits = std::str::from_utf8(&text[..length]).context("a number that isn't text")?;
    let value = u32::from_str_radix(digits, 16).with_context(|| format!("{digits:?} isn't a hex number"))?;
    ensure!(format!("{value:x}") == digits, "{digits:?} isn't written as %x writes it");
    Ok((value, length + 1))
}

impl Index {
    /// The index at [`INDEX_AT`] in `image`.
    pub fn parse(image: &[u8]) -> Result<Index> {
        let area =
            image.get(INDEX_AT..).ok_or_else(|| anyhow!("the image is too short to have an index at {INDEX_AT:#x}"))?;
        let mut entries = Vec::new();
        let mut at = 0;
        while !area[at..].starts_with(b"[end]") {
            let place = INDEX_AT + at;
            ensure!(area[at..].starts_with(b"[img]: "), "the index has neither [img]: nor [end] at {place:#x}");
            ensure!(entries.len() < 16, "the index lists more than 16 images");
            at += 7;
            let (start, used) =
                hex_field(&area[at..], b' ').with_context(|| format!("the index's entry at {place:#x}"))?;
            at += used;
            let (length, used) =
                hex_field(&area[at..], b' ').with_context(|| format!("the index's entry at {place:#x}"))?;
            at += used;
            let (crc, used) =
                hex_field(&area[at..], b' ').with_context(|| format!("the index's entry at {place:#x}"))?;
            at += used;
            let length_of_name = area[at..]
                .iter()
                .take(64)
                .position(|&byte| byte == b'[')
                .ok_or_else(|| anyhow!("the index's entry at {place:#x} has no end"))?;
            let name = &area[at..at + length_of_name];
            ensure!(
                !name.is_empty() && name.iter().all(|&byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)),
                "the index's entry at {place:#x} has the name {:?}",
                String::from_utf8_lossy(name)
            );
            entries.push(Entry { start, length, crc, name: String::from_utf8_lossy(name).into_owned() });
            at += length_of_name;
        }
        Ok(Index { entries })
    }

    /// As the image holds it.
    pub fn text(&self) -> Vec<u8> {
        let mut text: String = self.entries.iter().map(Entry::text).collect();
        text.push_str("[end]");
        text.into_bytes()
    }

    /// Where `name`'s entry begins in [`Index::text`].
    pub fn offset_of(&self, name: &str) -> Result<usize> {
        let position = self
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .ok_or_else(|| anyhow!("the index lists no {name}"))?;
        Ok(self.entries[..position].iter().map(|entry| entry.text().len()).sum())
    }

    pub fn get(&self, name: &str) -> Result<&Entry> {
        self.entries.iter().find(|entry| entry.name == name).ok_or_else(|| anyhow!("the index lists no {name}"))
    }

    fn get_mut(&mut self, name: &str) -> Result<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.name == name).ok_or_else(|| anyhow!("the index lists no {name}"))
    }
}

/// ATEN's footer, version 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footer {
    pub major: u8,
    pub minor: u8,
    /// The root filesystem's CRC-32 and length, 4 hex digits of each ([`Footer::info`]).
    pub rootfs: [u8; 8],
    pub webfs: [u8; 8],
}

impl Footer {
    /// The footer at the start of `bytes`.
    pub fn parse(bytes: &[u8]) -> Result<Footer> {
        ensure!(bytes.len() >= FOOTER && bytes.starts_with(FOOTER_MAGIC), "no ATENs_FW footer here");
        ensure!(
            bytes[18] == TAG_ROOT && bytes[27] == TAG_END,
            "the footer's tags are {:#04x} and {:#04x}, not version 3's 0x71 and 0x17",
            bytes[18],
            bytes[27]
        );
        let info = |at: usize| -> [u8; 8] { bytes[at..at + 8].try_into().expect("8 bytes") };
        Ok(Footer { major: bytes[8], minor: bytes[9], rootfs: info(10), webfs: info(19) })
    }

    pub fn bytes(&self) -> [u8; FOOTER] {
        let mut bytes = [0; FOOTER];
        bytes[..8].copy_from_slice(FOOTER_MAGIC);
        bytes[8] = self.major;
        bytes[9] = self.minor;
        bytes[10..18].copy_from_slice(&self.rootfs);
        bytes[18] = TAG_ROOT;
        bytes[19..27].copy_from_slice(&self.webfs);
        bytes[27] = TAG_END;
        bytes
    }

    /// What the footer keeps of an image: the first four hex digits of its CRC-32, then of its length, as `%x` writes
    /// them. An error for a CRC-32 under 0x10000000 or a length outside 0x100000 to 0xffffff: there another reading of
    /// the same 3.90 footer, the CRC-32's top 16 bits and the length's bits 8 to 23, would give other digits, so the
    /// image's acceptance would hang on which one the BMC uses.
    pub fn info(crc: u32, length: u32) -> Result<[u8; 8]> {
        ensure!(crc >= 0x1000_0000, "a CRC-32 of {crc:08x}, whose first four hex digits the footer reads two ways");
        ensure!(
            (0x10_0000..=0xFF_FFFF).contains(&length),
            "a length of {length:#x}, whose first four hex digits the footer reads two ways"
        );
        let text = format!("{:x}{:x}", crc >> 16, length >> 8);
        Ok(text.as_bytes().try_into().expect("four hex digits of each"))
    }

    pub fn said(info: &[u8; 8]) -> String {
        String::from_utf8_lossy(info).into_owned()
    }
}

/// What fills a stretch of the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    /// 0xff throughout: erased flash.
    Erased,
    Zeros,
    Data,
    Nothing,
}

impl Fill {
    pub fn of(bytes: &[u8]) -> Fill {
        match bytes.first() {
            None => Fill::Nothing,
            Some(&0xFF) if bytes.iter().all(|&byte| byte == 0xFF) => Fill::Erased,
            Some(&0) if bytes.iter().all(|&byte| byte == 0) => Fill::Zeros,
            Some(_) => Fill::Data,
        }
    }

    pub fn said(self) -> &'static str {
        match self {
            Fill::Erased => "erased (0xff)",
            Fill::Zeros => "zeros",
            Fill::Data => "data",
            Fill::Nothing => "nothing",
        }
    }
}

/// Files to put in place of an image's own, whole, by their paths in the root filesystem, `/` on the BMC, and in the web
/// filesystem, `/web` there.
#[derive(Debug, Clone, Default)]
pub struct Files {
    pub root: BTreeMap<String, Vec<u8>>,
    pub web: BTreeMap<String, Vec<u8>>,
}

/// The zlib level each filesystem's new files are compressed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Levels {
    pub root: u32,
    pub web: u32,
}

/// The image, read and checked.
#[derive(Debug, Clone)]
pub struct Image<'a> {
    pub bytes: &'a [u8],
    /// The kernel's partition table.
    pub partitions: Vec<Partition>,
    pub uimage: UImage,
    pub index: Index,
    pub footer: Footer,
    pub footer_at: usize,
    pub root: Cramfs<'a>,
    pub web: Cramfs<'a>,
}

impl<'a> Image<'a> {
    /// `bytes`, checked throughout: the index lists 3.90's four images in its order, each at the start of the kernel's
    /// partition for it and within it, each its CRC-32; the uImage's header and data match theirs; both cramfs
    /// filesystems read whole ([`Cramfs::parse`]), the root's as long as its entry, the web's 10 bytes shorter, the
    /// footer right after it, its two infos those of the index's entries; the rest of both partitions erased, and the
    /// index's partition zeros after it. An error says what didn't match.
    pub fn parse(bytes: &'a [u8]) -> Result<Image<'a>> {
        ensure!(bytes.len() == SIZE, "the image is {} bytes, not the flash's {SIZE}", bytes.len());
        let index = Index::parse(bytes)?;
        let names: Vec<&str> = index.entries.iter().map(|entry| entry.name.as_str()).collect();
        let expected: Vec<&str> = IMAGES.iter().map(|(image, _)| *image).collect();
        ensure!(names == expected, "the index lists {names:?}, not {expected:?}");
        for entry in &index.entries {
            ensure!(entry.range().end <= INDEX_AT, "{} runs past the index", entry.name);
            let crc = crate::crc32(&bytes[entry.range()]);
            ensure!(crc == entry.crc, "{} has the CRC-32 {crc:08x}, not the index's {:08x}", entry.name, entry.crc);
        }

        let kernel_entry = index.get(KERNEL)?;
        let kernel_bytes = &bytes[kernel_entry.range()];
        let uimage = kernel::uimage(kernel_bytes)?;
        ensure!(
            kernel::HEADER + uimage.size as usize == kernel_entry.length as usize,
            "the uImage is {} bytes, its index entry {}",
            kernel::HEADER + uimage.size as usize,
            kernel_entry.length
        );
        let partitions = kernel::partitions(kernel_bytes).context("the kernel's flash map")?;
        for (image, name) in IMAGES {
            let entry = index.get(image)?;
            let partition = kernel::named(&partitions, name)?;
            ensure!(
                entry.start == partition.offset && entry.length <= partition.size,
                "{image}, {} bytes at {:#x}, doesn't start the kernel's partition {name}, {:#x} bytes at {:#x}, within it",
                entry.length,
                entry.start,
                partition.size,
                partition.offset
            );
        }
        let index_partition = kernel::named(&partitions, INDEX_PARTITION)?;
        ensure!(
            index_partition.offset as usize == INDEX_AT,
            "the kernel's {INDEX_PARTITION} is at {:#x}, not the index's {INDEX_AT:#x}",
            index_partition.offset
        );
        let text = index.text();
        ensure!(
            Fill::of(&bytes[INDEX_AT + text.len()..index_partition.range().end]) == Fill::Zeros,
            "the index's partition holds more than zeros after its [end]"
        );

        let root_entry = index.get(ROOTFS)?;
        let root = Cramfs::parse(&bytes[root_entry.range()]).context("the root filesystem")?;
        ensure!(
            root.bytes.len() == root_entry.length as usize,
            "the root cramfs is {} bytes, its index entry {}",
            root.bytes.len(),
            root_entry.length
        );
        let root_partition = kernel::named(&partitions, ROOT_PARTITION)?;
        ensure!(
            matches!(
                Fill::of(&bytes[root_entry.range().end..root_partition.range().end]),
                Fill::Erased | Fill::Nothing
            ),
            "the root filesystem's partition isn't erased after it"
        );

        let web_entry = index.get(WEBFS)?;
        let web_partition = kernel::named(&partitions, WEB_PARTITION)?;
        let web =
            Cramfs::parse(&bytes[web_entry.start as usize..web_partition.range().end]).context("the web filesystem")?;
        ensure!(
            web.bytes.len() + FOOTER_COVERED == web_entry.length as usize,
            "the web cramfs is {} bytes, and its index entry {}, not 10 more",
            web.bytes.len(),
            web_entry.length
        );
        let footer_at = web_entry.start as usize + web.bytes.len();
        ensure!(
            footer_at + FOOTER <= web_partition.range().end,
            "the footer doesn't fit in the web filesystem's partition"
        );
        let footer = Footer::parse(&bytes[footer_at..])
            .with_context(|| format!("after the web filesystem, at {footer_at:#x}"))?;
        let rootfs = Footer::info(root_entry.crc, root_entry.length)?;
        let webfs = Footer::info(web_entry.crc, web_entry.length)?;
        ensure!(
            footer.rootfs == rootfs,
            "the footer keeps {} for the root filesystem, and its entry gives {}",
            Footer::said(&footer.rootfs),
            Footer::said(&rootfs)
        );
        ensure!(
            footer.webfs == webfs,
            "the footer keeps {} for the web filesystem, and its entry gives {}",
            Footer::said(&footer.webfs),
            Footer::said(&webfs)
        );
        ensure!(
            Fill::of(&bytes[footer_at + FOOTER..web_partition.range().end]) == Fill::Erased,
            "the web filesystem's partition isn't erased after the footer"
        );
        let footers = bytes.windows(FOOTER_MAGIC.len()).filter(|window| window == FOOTER_MAGIC).count();
        ensure!(footers == 1, "the image has {footers} ATENs_FW footers, not one");

        Ok(Image { bytes, partitions, uimage, index, footer, footer_at, root, web })
    }

    /// The kernel's partition for the root filesystem.
    pub fn root_partition(&self) -> &Partition {
        kernel::named(&self.partitions, ROOT_PARTITION).expect("checked by parse")
    }

    /// The kernel's partition for the web filesystem.
    pub fn web_partition(&self) -> &Partition {
        kernel::named(&self.partitions, WEB_PARTITION).expect("checked by parse")
    }

    /// The kernel's partition for the index.
    pub fn index_partition(&self) -> &Partition {
        kernel::named(&self.partitions, INDEX_PARTITION).expect("checked by parse")
    }

    /// The image again, its root and web filesystems rebuilt with `files` ([`Cramfs::rebuild`]): the footer right after
    /// the web filesystem, its infos of both anew, and the rest of each partition erased; the index's entries for both
    /// given their new lengths and CRC-32s, the index's old text zeroed first. Everything else the same bytes. With no
    /// file, the same image. The files are compressed at zlib's best, 9, or, where that gives their filesystem a CRC-32
    /// the footer reads two ways ([`Footer::info`]), at the next level down that doesn't: the image, and the levels. An
    /// error if a filesystem, the web's with the footer, would outgrow the kernel's partition for it.
    pub fn rebuild(&self, files: &Files) -> Result<(Vec<u8>, Levels)> {
        let (root, root_level) = self.rebuilt(&self.root, &files.root, self.root_partition(), 0, "root", b"")?;
        let covered = &self.footer.bytes()[..FOOTER_COVERED];
        let (web, web_level) = self.rebuilt(&self.web, &files.web, self.web_partition(), FOOTER, "web", covered)?;

        let mut out = self.bytes.to_vec();
        let (root_area, web_area) = (self.root_partition().range(), self.web_partition().range());
        let root_end = root_area.start + root.len();
        out[root_area.start..root_end].copy_from_slice(&root);
        out[root_end..root_area.end].fill(0xFF);
        let footer_at = web_area.start + web.len();
        out[web_area.start..footer_at].copy_from_slice(&web);
        out[footer_at..footer_at + FOOTER_COVERED].copy_from_slice(covered);
        out[footer_at + FOOTER..web_area.end].fill(0xFF);

        let mut index = self.index.clone();
        for (name, start, length) in
            [(ROOTFS, root_area.start, root.len()), (WEBFS, web_area.start, web.len() + FOOTER_COVERED)]
        {
            let entry = index.get_mut(name)?;
            entry.length = u32::try_from(length)?;
            entry.crc = crate::crc32(&out[start..start + length]);
        }
        let info = |name: &str| -> Result<[u8; 8]> {
            let entry = index.get(name)?;
            Footer::info(entry.crc, entry.length).with_context(|| format!("the rebuilt {name}"))
        };
        let footer = Footer { rootfs: info(ROOTFS)?, webfs: info(WEBFS)?, ..self.footer.clone() };
        out[footer_at..footer_at + FOOTER].copy_from_slice(&footer.bytes());

        let (old, new) = (self.index.text(), index.text());
        ensure!(new.len() <= self.index_partition().size as usize, "the index would outgrow its partition");
        out[INDEX_AT..INDEX_AT + old.len().max(new.len())].fill(0);
        out[INDEX_AT..INDEX_AT + new.len()].copy_from_slice(&new);
        Ok((out, Levels { root: root_level, web: web_level }))
    }

    /// `fs`, the filesystem called `name`, written again with `files` for `partition`, whose last `after` bytes are to
    /// stay free, at the highest level whose CRC-32, over it and `covered` after it, has the 8 hex digits the footer
    /// reads one way: it, and the level.
    fn rebuilt(
        &self,
        fs: &Cramfs,
        files: &BTreeMap<String, Vec<u8>>,
        partition: &Partition,
        after: usize,
        name: &str,
        covered: &[u8],
    ) -> Result<(Vec<u8>, u32)> {
        let partition = partition.range();
        let mut tried = Vec::new();
        for level in (1..=9).rev() {
            let bytes = fs.rebuild(files, level)?;
            ensure!(
                bytes.len() + after <= partition.len(),
                "the {name} filesystem would be {:#x} bytes, which with the {after} after it outgrows its partition, {:#x} bytes from {:#x}, as the kernel's table gives it",
                bytes.len(),
                partition.len(),
                partition.start
            );
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(&bytes);
            hasher.update(covered);
            if hasher.finalize() >= 0x1000_0000 {
                return Ok((bytes, level));
            }
            tried.push(level);
            if files.is_empty() {
                break;
            }
        }
        bail!(
            "the rebuilt {name} filesystem's CRC-32 has fewer than 8 hex digits at every zlib level tried, {tried:?}, so ATEN's footer would read it two ways"
        )
    }

    /// What the image holds, partition by partition, as the kernel maps the flash, and what lies between them.
    pub fn map(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut covered = 0usize;
        let mut partitions: Vec<&Partition> =
            self.partitions.iter().filter(|partition| partition.name != "all_part").collect();
        partitions.sort_by_key(|partition| partition.offset);
        for partition in partitions {
            let range = partition.range();
            if range.start > covered {
                lines.push(format!(
                    "{} (no partition): {}",
                    crate::said(&(covered..range.start)),
                    Fill::of(&self.bytes[covered..range.start]).said()
                ));
            }
            let entry =
                self.index.entries.iter().find(|entry| entry.start as usize == range.start && entry.name != WEBFS);
            let held = if partition.name == WEB_PARTITION {
                let entry = self.index.get(WEBFS).expect("checked by parse");
                format!(
                    "{}, a cramfs of {:#x} bytes and ATEN's footer at {:#x}, the index's {:#x} bytes CRC-32 {:08x}; then {}",
                    entry.name,
                    self.web.bytes.len(),
                    self.footer_at,
                    entry.length,
                    entry.crc,
                    Fill::of(&self.bytes[self.footer_at + FOOTER..range.end]).said()
                )
            } else if partition.name == INDEX_PARTITION {
                format!(
                    "the index, {} bytes; then {}",
                    self.index.text().len(),
                    Fill::of(&self.bytes[INDEX_AT + self.index.text().len()..range.end]).said()
                )
            } else if let Some(entry) = entry {
                format!(
                    "{}, {:#x} bytes, CRC-32 {:08x}; then {}",
                    entry.name,
                    entry.length,
                    entry.crc,
                    Fill::of(&self.bytes[entry.range().end..range.end]).said()
                )
            } else {
                Fill::of(&self.bytes[range.clone()]).said().to_string()
            };
            lines.push(format!("{} {}: {held}", crate::said(&range), partition.name));
            covered = range.end;
        }
        if covered < SIZE {
            lines.push(format!(
                "{} (no partition): {}",
                crate::said(&(covered..SIZE)),
                Fill::of(&self.bytes[covered..]).said()
            ));
        }
        lines
    }
}

/// The bytes of `image` that may differ after [`Image::rebuild`]: the root filesystem's partition; the web
/// filesystem's; and the index, from its entry for the root filesystem to the end of the longer of `image`'s text and
/// `rebuilt`'s, in which only the two filesystems' entries may.
pub fn rebuilt_areas(image: &Image, rebuilt: &Image) -> Result<Vec<Range<usize>>> {
    for name in [UBOOT, KERNEL] {
        ensure!(image.index.get(name)? == rebuilt.index.get(name)?, "the rebuilt index's entry for {name} changed");
    }
    let from = INDEX_AT + image.index.offset_of(ROOTFS)?;
    let to = INDEX_AT + image.index.text().len().max(rebuilt.index.text().len());
    Ok(vec![image.root_partition().range(), image.web_partition().range(), from..to])
}
