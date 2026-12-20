//! The kernel's own map of the flash: ATEN's Linux 2.6.28.9 for the AST2400 is a U-Boot uImage of a gzip'd image, and
//! its MTD partition table, compiled in, says where each part of the SPI flash is: so how far the web filesystem may
//! grow, read from the firmware itself rather than taken on trust. In 3.90 it holds seven: bootloader at 0 (1 MiB),
//! nvram at 0x100000 (3 MiB), rootFS at 0x400000 (16 MiB), kernel at 0x1400000 (3 MiB), webpage at 0x1700000
//! (0x840000), all_part at 0 (0x1fc0000) and uboot_env at 0x1fc0000 (64 KiB).

use std::io::Read;

use anyhow::{Context, Result, anyhow, bail, ensure};

/// A uImage's header: 64 bytes, big-endian.
pub const HEADER: usize = 64;
pub const MAGIC: u32 = 0x2705_1956;

/// The AST2400's DRAM starts at this physical address, and the kernel maps it at ARM's PAGE_OFFSET: a pointer in the
/// kernel is its load address's place in the image, moved by the difference.
pub const DRAM: u32 = 0x4000_0000;
pub const PAGE_OFFSET: u32 = 0xC000_0000;

/// The flash, a Macronix MX25L25635E (the kernel names it): 32 MiB, erased in blocks of 64 KiB.
pub const FLASH: u32 = 0x200_0000;
pub const ERASE_BLOCK: u32 = 0x1_0000;

/// A uImage's header, as U-Boot reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UImage {
    pub time: u32,
    /// The data's length, after the header.
    pub size: u32,
    pub load: u32,
    pub entry: u32,
    pub data_crc: u32,
    pub os: u8,
    pub arch: u8,
    pub kind: u8,
    /// 1, gzip.
    pub compression: u8,
    pub name: String,
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The uImage at the start of `bytes`, its header's CRC-32 and its data's checked.
pub fn uimage(bytes: &[u8]) -> Result<UImage> {
    ensure!(bytes.len() >= HEADER, "the kernel is {} bytes, too short for a uImage's header", bytes.len());
    ensure!(be32(bytes, 0) == MAGIC, "the kernel isn't a uImage: its magic is {:08x}", be32(bytes, 0));
    let mut header = bytes[..HEADER].to_vec();
    header[4..8].fill(0);
    let header_crc = crate::crc32(&header);
    ensure!(
        header_crc == be32(bytes, 4),
        "the uImage's header has the CRC-32 {header_crc:08x}, not the {:08x} it gives",
        be32(bytes, 4)
    );
    let image = UImage {
        time: be32(bytes, 8),
        size: be32(bytes, 12),
        load: be32(bytes, 16),
        entry: be32(bytes, 20),
        data_crc: be32(bytes, 24),
        os: bytes[28],
        arch: bytes[29],
        kind: bytes[30],
        compression: bytes[31],
        name: String::from_utf8_lossy(&bytes[32..64]).trim_end_matches('\0').to_string(),
    };
    let data = bytes
        .get(HEADER..HEADER + image.size as usize)
        .ok_or_else(|| anyhow!("the uImage's data, {} bytes, runs past the kernel's end", image.size))?;
    let data_crc = crate::crc32(data);
    ensure!(
        data_crc == image.data_crc,
        "the uImage's data has the CRC-32 {data_crc:08x}, not the {:08x} its header gives",
        image.data_crc
    );
    Ok(image)
}

/// A partition of the flash, as the kernel's MTD table gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub offset: u32,
    pub size: u32,
}

impl Partition {
    pub fn range(&self) -> std::ops::Range<usize> {
        self.offset as usize..(self.offset + self.size) as usize
    }
}

/// The partition named `name` in `partitions`: an error for none, or more than one.
pub fn named<'a>(partitions: &'a [Partition], name: &str) -> Result<&'a Partition> {
    let found: Vec<&Partition> = partitions.iter().filter(|partition| partition.name == name).collect();
    match found[..] {
        [partition] => Ok(partition),
        _ => bail!("the kernel's flash map has {} partitions named {name}, not one", found.len()),
    }
}

/// The kernel `bytes`, a uImage, decompressed.
pub fn decompressed(bytes: &[u8]) -> Result<(UImage, Vec<u8>)> {
    let header = uimage(bytes)?;
    ensure!(header.compression == 1, "the uImage is compressed by U-Boot's method {}, not gzip", header.compression);
    let mut image = Vec::new();
    flate2::read::GzDecoder::new(&bytes[HEADER..HEADER + header.size as usize])
        .read_to_end(&mut image)
        .context("gunzipping the kernel")?;
    Ok((header, image))
}

/// The MTD partition table compiled into the kernel `bytes`, a uImage. In 2.6.28 a `struct mtd_partition` is six
/// 32-bit words: the name's pointer, the size, the offset, mask_flags, ecclayout and mtdp. The table is the one run of
/// at least five of them in the kernel whose names are strings in it, whose sizes and offsets are whole erase blocks
/// within the flash, whose last two words are null, and whose first partition starts at 0. An error for none, or more
/// than one.
pub fn partitions(bytes: &[u8]) -> Result<Vec<Partition>> {
    let (header, image) = decompressed(bytes)?;
    let base = header
        .load
        .checked_sub(DRAM)
        .and_then(|offset| offset.checked_add(PAGE_OFFSET))
        .ok_or_else(|| anyhow!("the kernel loads at {:#x}, outside the AST2400's DRAM", header.load))?;
    table(&image, base)
}

/// The partition table in `image`, a kernel whose first byte is at the virtual address `base`.
pub fn table(image: &[u8], base: u32) -> Result<Vec<Partition>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 24 <= image.len() {
        let run = run_at(image, base, at);
        if run.len() >= 5 && run[0].offset == 0 {
            at += 24 * run.len();
            found.push(run);
        } else {
            at += 4;
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        count => bail!("the kernel has {count} runs that read as an MTD partition table, not one"),
    }
}

/// The partitions that read as `struct mtd_partition`s from `at` on, in a row.
fn run_at(image: &[u8], base: u32, mut at: usize) -> Vec<Partition> {
    let mut run = Vec::new();
    while at + 24 <= image.len() {
        let (pointer, size, offset) = (le32(image, at), le32(image, at + 4), le32(image, at + 8));
        let (ecclayout, mtdp) = (le32(image, at + 16), le32(image, at + 20));
        let fits = offset.checked_add(size).is_some_and(|end| end <= FLASH);
        if ecclayout != 0 || mtdp != 0 || size == 0 || size % ERASE_BLOCK != 0 || offset % ERASE_BLOCK != 0 || !fits {
            break;
        }
        let Some(name) = string_at(image, base, pointer) else {
            break;
        };
        run.push(Partition { name, offset, size });
        at += 24;
    }
    run
}

/// The string at the virtual address `pointer` in `image`: 1 to 32 printable characters, then a NUL.
fn string_at(image: &[u8], base: u32, pointer: u32) -> Option<String> {
    let at = pointer.checked_sub(base)? as usize;
    let rest = image.get(at..)?;
    let end = rest.iter().take(33).position(|&byte| byte == 0)?;
    let name = &rest[..end];
    (end > 0 && name.iter().all(u8::is_ascii_graphic)).then(|| String::from_utf8_lossy(name).into_owned())
}
