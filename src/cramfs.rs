//! cramfs, little-endian, as mkcramfs 1.1 writes it and Linux 2.6.28 reads it: the BMC's root and web filesystems.
//!
//! The layout: a 76-byte superblock, whose last 12 bytes are the root's inode; then every directory's entries, each an
//! inode of 12 bytes and its name padded to 4, a directory's entries together; then each file's data, its blocks'
//! pointers (where each block ends, from the filesystem's start) and its blocks, each a 4 KiB page compressed with
//! zlib, alone; files the same share one copy. Each file's data ends padded to 4 bytes, and the whole to 4 KiB, with
//! zeros. The superblock keeps the size, a CRC-32 of the whole with its own field zeroed, and the count of blocks
//! and of inodes.
//!
//! [`Cramfs::parse`] reads one and checks that its parts tile it, every byte accounted for, so [`Cramfs::rebuild`]
//! can write it again: the superblock and the directories as they were, each file's data in its place in the same
//! order, an unchanged file's compressed blocks the same bytes, only their pointers and inode moved along, and a
//! replaced file compressed anew. With nothing replaced, that is the same bytes, without having to match zlib's
//! output.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::ops::Range;

use anyhow::{Context, Result, anyhow, bail, ensure};

pub const MAGIC: u32 = 0x28cd_3d45;
pub const SIGNATURE: &[u8; 16] = b"Compressed ROMFS";
/// The superblock, the root's inode its last 12 bytes.
pub const SUPERBLOCK: usize = 76;
const ROOT_INODE: usize = 64;
const CRC_AT: usize = 32;
const INODE: usize = 12;
/// A page: each block holds this much, uncompressed.
pub const PAGE: usize = 4096;
/// The flags mkcramfs 1.1 sets: the superblock keeps the size, CRC and counts, and directories are sorted.
pub const FLAG_FSID_VERSION_2: u32 = 0x1;
pub const FLAG_SORTED_DIRS: u32 = 0x2;
/// A file's size is 24 bits.
pub const MAX_SIZE: usize = (1 << 24) - 1;
/// The kernel refuses a compressed block longer than two pages.
pub const MAX_BLOCK: usize = 2 * PAGE;

/// An inode, as cramfs packs it into 12 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inode {
    pub mode: u16,
    pub uid: u16,
    /// 24 bits; a device's number for a device.
    pub size: u32,
    pub gid: u8,
    /// The name's length, in 4-byte words.
    pub namelen: u8,
    /// 26 bits, in 4-byte words: where a file's data or a directory's entries are; 0 for none.
    pub offset: u32,
}

impl Inode {
    pub fn parse(bytes: &[u8]) -> Inode {
        let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let (first, second, third) = (word(0), word(4), word(8));
        Inode {
            mode: first as u16,
            uid: (first >> 16) as u16,
            size: second & 0xFF_FFFF,
            gid: (second >> 24) as u8,
            namelen: (third & 0x3F) as u8,
            offset: third >> 6,
        }
    }

    pub fn bytes(&self) -> [u8; INODE] {
        let mut bytes = [0; INODE];
        bytes[0..4].copy_from_slice(&(u32::from(self.mode) | (u32::from(self.uid) << 16)).to_le_bytes());
        bytes[4..8].copy_from_slice(&((self.size & 0xFF_FFFF) | (u32::from(self.gid) << 24)).to_le_bytes());
        bytes[8..12].copy_from_slice(&(u32::from(self.namelen & 0x3F) | (self.offset << 6)).to_le_bytes());
        bytes
    }

    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }

    pub fn is_link(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
}

/// A file, link, directory or other node: its path from the filesystem's root ("" for the root), and where its inode is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub path: String,
    pub at: usize,
    pub inode: Inode,
}

/// One file's or link's data where it lies: its pointers, then its blocks; and the nodes whose data it is, more than one
/// where mkcramfs found files the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub start: usize,
    /// Where each block ends, as its pointer says.
    pub ends: Vec<usize>,
    /// Its bytes, uncompressed.
    pub size: usize,
    /// Indexes into [`Cramfs::nodes`].
    pub nodes: Vec<usize>,
}

impl Chunk {
    /// Where its first block begins, after its pointers.
    pub fn blocks_start(&self) -> usize {
        self.start + 4 * self.ends.len()
    }

    /// Where its last block ends.
    pub fn end(&self) -> usize {
        self.ends.last().copied().unwrap_or(self.blocks_start())
    }

    /// Each compressed block's place.
    pub fn blocks(&self) -> Vec<Range<usize>> {
        let mut begin = self.blocks_start();
        self.ends
            .iter()
            .map(|&end| {
                let block = begin..end;
                begin = end;
                block
            })
            .collect()
    }
}

/// A cramfs, read and checked.
#[derive(Debug, Clone)]
pub struct Cramfs<'a> {
    /// Its bytes, as long as its superblock says.
    pub bytes: &'a [u8],
    pub flags: u32,
    pub crc: u32,
    pub edition: u32,
    /// The blocks of its files' data, as the superblock counts them.
    pub blocks: u32,
    /// Its inodes, the root's among them, as the superblock counts them.
    pub files: u32,
    pub name: String,
    /// The root first, then each directory's entries as they lie.
    pub nodes: Vec<Node>,
    /// Where its directories' entries end, and its files' data begins.
    pub directories_end: usize,
    /// Its files' data, in the order it lies.
    pub chunks: Vec<Chunk>,
    /// Where its files' data ends, before the padding to 4 KiB.
    pub data_end: usize,
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// The CRC-32 a superblock keeps for `bytes`: of all of them, its own field zeroed.
pub fn crc_of(bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[..CRC_AT]);
    hasher.update(&[0; 4]);
    hasher.update(&bytes[CRC_AT + 4..]);
    hasher.finalize()
}

/// `size` rounded up to 4 bytes, as mkcramfs ends each file's data.
fn align4(size: usize) -> usize {
    size.next_multiple_of(4)
}

impl<'a> Cramfs<'a> {
    /// The cramfs at the start of `region`, which may run on past its end. Every part checked: its magic, flags and
    /// CRC-32; its directories, which must lie one after the other from the superblock on; its files' data, which must
    /// lie one after the other from there, each block a whole zlib stream of its page, with nothing but zeros between
    /// them and after them; and its superblock's counts. An error says what didn't fit.
    pub fn parse(region: &'a [u8]) -> Result<Cramfs<'a>> {
        ensure!(region.len() >= SUPERBLOCK, "{} bytes, too short for a cramfs superblock", region.len());
        let magic = le32(region, 0);
        ensure!(magic == MAGIC, "no cramfs here: its magic is {magic:08x}, not {MAGIC:08x}");
        let size = le32(region, 4) as usize;
        let flags = le32(region, 8);
        ensure!(&region[16..32] == SIGNATURE, "its signature isn't \"Compressed ROMFS\"");
        ensure!(
            flags == FLAG_FSID_VERSION_2 | FLAG_SORTED_DIRS,
            "its flags are {flags:#x}, not the {:#x} mkcramfs 1.1 sets (no holes, no shifted root, no other block pointers)",
            FLAG_FSID_VERSION_2 | FLAG_SORTED_DIRS
        );
        ensure!(le32(region, 12) == 0, "its superblock's reserved word isn't zero");
        ensure!(
            (SUPERBLOCK..=region.len()).contains(&size),
            "its superblock gives {size} bytes, and its region has {}",
            region.len()
        );
        ensure!(
            size.is_multiple_of(PAGE),
            "its size, {size} bytes, isn't a whole number of 4 KiB pages, as mkcramfs 1.1 pads it"
        );
        let bytes = &region[..size];
        let crc = le32(bytes, CRC_AT);
        let computed = crc_of(bytes);
        ensure!(computed == crc, "its CRC-32 is {computed:08x}, not the {crc:08x} its superblock gives");
        let root = Inode::parse(&bytes[ROOT_INODE..SUPERBLOCK]);
        ensure!(root.is_dir() && root.size > 0, "its root isn't a directory with entries");
        ensure!(
            root.offset as usize * 4 == SUPERBLOCK,
            "its root's entries begin at {}, not right after the superblock",
            root.offset * 4
        );

        // Every directory's entries, from the root down.
        let mut nodes = vec![Node { path: String::new(), at: ROOT_INODE, inode: root }];
        let mut directories: Vec<Range<usize>> = Vec::new();
        let mut queue = VecDeque::from([0]);
        while let Some(directory) = queue.pop_front() {
            let Node { path: parent, inode, .. } = nodes[directory].clone();
            if inode.size == 0 {
                ensure!(inode.offset == 0, "the empty directory {parent}/ points at entries");
                continue;
            }
            let start = inode.offset as usize * 4;
            let end = start + inode.size as usize;
            ensure!(
                start >= SUPERBLOCK && end <= size,
                "{parent}/'s entries, {start} to {end}, aren't in the filesystem"
            );
            ensure!(
                !directories.iter().any(|seen| seen.start < end && start < seen.end),
                "{parent}/'s entries overlap another directory's"
            );
            directories.push(start..end);
            let mut at = start;
            while at < end {
                ensure!(at + INODE <= end, "{parent}/ ends inside an entry's inode, at {at}");
                let inode = Inode::parse(&bytes[at..at + INODE]);
                let name_end = at + INODE + usize::from(inode.namelen) * 4;
                ensure!(inode.namelen > 0 && name_end <= end, "{parent}/ has an entry at {at} whose name doesn't fit");
                let raw = &bytes[at + INODE..name_end];
                let length = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
                ensure!(
                    length > 0 && raw[length..].iter().all(|&byte| byte == 0),
                    "{parent}/ has an entry at {at} with an empty or ill-padded name"
                );
                let name = std::str::from_utf8(&raw[..length])
                    .with_context(|| format!("{parent}/ has an entry at {at} whose name isn't UTF-8"))?;
                ensure!(name != "." && name != ".." && !name.contains('/'), "{parent}/ has an entry named {name:?}");
                nodes.push(Node { path: format!("{parent}/{name}"), at, inode });
                if inode.is_dir() {
                    queue.push_back(nodes.len() - 1);
                }
                at = name_end;
            }
        }
        directories.sort_by_key(|directory| directory.start);
        let mut directories_end = SUPERBLOCK;
        for directory in &directories {
            ensure!(
                directory.start == directories_end,
                "the directories' entries leave {directories_end} to {} unaccounted for",
                directory.start
            );
            directories_end = directory.end;
        }

        // Every file's and link's data, by where it lies.
        let mut by_start: BTreeMap<usize, Chunk> = BTreeMap::new();
        for (index, node) in nodes.iter().enumerate() {
            let inode = node.inode;
            if inode.is_dir() {
                continue;
            }
            if !(inode.is_file() || inode.is_link()) || inode.size == 0 {
                ensure!(inode.offset == 0, "{} has no data, and points at some", node.path);
                continue;
            }
            ensure!(inode.offset != 0, "{} has {} bytes and no data", node.path, inode.size);
            let start = inode.offset as usize * 4;
            if let Some(chunk) = by_start.get_mut(&start) {
                ensure!(
                    chunk.size == inode.size as usize,
                    "{} shares its data with another file of another size",
                    node.path
                );
                chunk.nodes.push(index);
                continue;
            }
            let count = (inode.size as usize).div_ceil(PAGE);
            let blocks_start = start + 4 * count;
            ensure!(
                start >= directories_end && blocks_start <= size,
                "{}'s data, at {start}, isn't after the directories and in the filesystem",
                node.path
            );
            let mut ends = Vec::with_capacity(count);
            let mut begin = blocks_start;
            for block in 0..count {
                let end = le32(bytes, start + 4 * block) as usize;
                ensure!(
                    end > begin,
                    "{}'s block {block} ends at {end}, not after it begins at {begin} (a hole, which mkcramfs 1.1 doesn't write)",
                    node.path
                );
                ensure!(
                    end - begin <= MAX_BLOCK && end <= size,
                    "{}'s block {block}, {begin} to {end}, is too long or past the end",
                    node.path
                );
                ends.push(end);
                begin = end;
            }
            by_start.insert(start, Chunk { start, ends, size: inode.size as usize, nodes: vec![index] });
        }
        let chunks: Vec<Chunk> = by_start.into_values().collect();
        let mut data_end = directories_end;
        for chunk in &chunks {
            ensure!(chunk.start == data_end, "the files' data leaves {data_end} to {} unaccounted for", chunk.start);
            data_end = align4(chunk.end());
            ensure!(
                bytes[chunk.end()..data_end].iter().all(|&byte| byte == 0),
                "the padding after the data at {} isn't zeros",
                chunk.start
            );
        }
        ensure!(
            bytes[data_end..].iter().all(|&byte| byte == 0),
            "its bytes from the files' data's end, {data_end}, to its end aren't zeros"
        );
        ensure!(
            size == data_end.next_multiple_of(PAGE),
            "its size, {size}, isn't its data's end, {data_end}, rounded up to 4 KiB"
        );

        let counted: usize = chunks.iter().map(|chunk| chunk.ends.len()).sum();
        let blocks = le32(bytes, 40);
        ensure!(blocks as usize == counted, "its superblock counts {blocks} blocks, and its files' data has {counted}");
        let files = le32(bytes, 44);
        ensure!(files as usize == nodes.len(), "its superblock counts {files} inodes, and it has {}", nodes.len());

        let cramfs = Cramfs {
            bytes,
            flags,
            crc,
            edition: le32(bytes, 36),
            blocks,
            files,
            name: String::from_utf8_lossy(&bytes[48..64]).trim_end_matches('\0').to_string(),
            nodes,
            directories_end,
            chunks,
            data_end,
        };
        // Each block a whole zlib stream of its page.
        for chunk in &cramfs.chunks {
            cramfs.inflate(chunk).with_context(|| format!("{}'s data", cramfs.nodes[chunk.nodes[0]].path))?;
        }
        Ok(cramfs)
    }

    /// The index of the node at `path` ("/novnc/include/keyboard.js").
    pub fn find(&self, path: &str) -> Result<usize> {
        self.nodes.iter().position(|node| node.path == path).ok_or_else(|| anyhow!("the filesystem has no {path}"))
    }

    /// The index of the chunk holding node `index`'s data: none for a node with no data.
    pub fn chunk_of(&self, index: usize) -> Option<usize> {
        self.chunks.iter().position(|chunk| chunk.nodes.contains(&index))
    }

    /// The regular files, their paths sorted.
    pub fn files(&self) -> Vec<&Node> {
        let mut files: Vec<&Node> = self.nodes.iter().filter(|node| node.inode.is_file()).collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    }

    /// The file or link at `path`, uncompressed.
    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let index = self.find(path)?;
        let inode = self.nodes[index].inode;
        ensure!(inode.is_file() || inode.is_link(), "{path} is neither a file nor a link");
        match self.chunk_of(index) {
            Some(chunk) => self.inflate(&self.chunks[chunk]),
            None => Ok(Vec::new()),
        }
    }

    /// `chunk`'s data, uncompressed: each block one whole zlib stream, of a whole page but the last.
    pub fn inflate(&self, chunk: &Chunk) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(chunk.size);
        for (number, block) in chunk.blocks().into_iter().enumerate() {
            let want = (chunk.size - number * PAGE).min(PAGE);
            let mut inflater = flate2::Decompress::new(true);
            let mut page = Vec::with_capacity(want + 1);
            let status =
                inflater.decompress_vec(&self.bytes[block.clone()], &mut page, flate2::FlushDecompress::Finish);
            let whole = matches!(status, Ok(flate2::Status::StreamEnd)) && inflater.total_in() as usize == block.len();
            ensure!(
                whole && page.len() == want,
                "block {number}, at {}, isn't one zlib stream of {want} bytes",
                block.start
            );
            data.extend_from_slice(&page);
        }
        Ok(data)
    }

    /// The filesystem written again, each file in `replacements`, by path, holding its new bytes. Everything else as it
    /// was: the superblock and the directories, each file's data in its place in the same order, an unchanged file's
    /// compressed blocks the same bytes, only its pointers and its inode's offset moved along; a replaced file's pages
    /// compressed anew with zlib at `level`, 1 to 9; then the size, the count of blocks and the CRC-32. With no
    /// replacement, the same bytes. An error for a replacement that names no regular file with data, shares its data
    /// with another, or is empty or too long for cramfs.
    pub fn rebuild(&self, replacements: &BTreeMap<String, Vec<u8>>, level: u32) -> Result<Vec<u8>> {
        ensure!((1..=9).contains(&level), "zlib's level {level}, not 1 to 9");
        let mut replaced: BTreeMap<usize, &[u8]> = BTreeMap::new();
        for (path, content) in replacements {
            let index = self.find(path)?;
            ensure!(self.nodes[index].inode.is_file(), "{path} isn't a regular file");
            ensure!(
                !content.is_empty() && content.len() <= MAX_SIZE,
                "{path} would be {} bytes: cramfs takes 1 to {MAX_SIZE}",
                content.len()
            );
            let chunk = self.chunk_of(index).ok_or_else(|| anyhow!("{path} is empty, so has no data to replace"))?;
            if let [_, _, ..] = self.chunks[chunk].nodes[..] {
                let others: BTreeSet<&str> = self.chunks[chunk]
                    .nodes
                    .iter()
                    .map(|&node| self.nodes[node].path.as_str())
                    .filter(|other| other != path)
                    .collect();
                bail!("{path} shares its data with {others:?}, the same file: replace them together");
            }
            replaced.insert(chunk, content);
        }

        let mut out = self.bytes[..self.directories_end].to_vec();
        let mut blocks = 0usize;
        for (number, chunk) in self.chunks.iter().enumerate() {
            let start = out.len();
            let size = match replaced.get(&number) {
                Some(content) => {
                    blocks += compress_into(&mut out, content, level)?;
                    content.len()
                }
                None => {
                    for &end in &chunk.ends {
                        let moved =
                            u32::try_from(end - chunk.start + start).context("the filesystem outgrows 4 GiB")?;
                        out.extend_from_slice(&moved.to_le_bytes());
                    }
                    out.extend_from_slice(&self.bytes[chunk.blocks_start()..chunk.end()]);
                    blocks += chunk.ends.len();
                    chunk.size
                }
            };
            out.resize(align4(out.len()), 0);
            let offset = u32::try_from(start / 4)
                .ok()
                .filter(|offset| *offset < 1 << 26)
                .ok_or_else(|| anyhow!("data at {start}, past cramfs's reach"))?;
            for &node in &chunk.nodes {
                let Node { at, inode, .. } = &self.nodes[node];
                let inode = Inode { offset, size: size as u32, ..*inode };
                out[*at..*at + INODE].copy_from_slice(&inode.bytes());
            }
        }
        out.resize(out.len().next_multiple_of(PAGE), 0);
        let size = u32::try_from(out.len()).context("the filesystem outgrows 4 GiB")?;
        put32(&mut out, 4, size);
        put32(&mut out, 40, u32::try_from(blocks)?);
        let crc = crc_of(&out);
        put32(&mut out, CRC_AT, crc);
        Ok(out)
    }
}

/// `content`'s pointers and pages, each compressed alone with zlib at `level`, put on the end of `out`: how many blocks.
fn compress_into(out: &mut Vec<u8>, content: &[u8], level: u32) -> Result<usize> {
    let start = out.len();
    let count = content.len().div_ceil(PAGE);
    out.resize(start + 4 * count, 0);
    for (number, page) in content.chunks(PAGE).enumerate() {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
        encoder.write_all(page)?;
        let block = encoder.finish()?;
        ensure!(block.len() <= MAX_BLOCK, "a page compressed to {} bytes, more than the kernel takes", block.len());
        out.extend_from_slice(&block);
        let end = u32::try_from(out.len()).context("the filesystem outgrows 4 GiB")?;
        put32(out, start + 4 * number, end);
    }
    Ok(count)
}
