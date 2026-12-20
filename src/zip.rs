//! Supermicro's zip, read without a zip library: its central directory, found by its end record, and one entry
//! inflated and checked against the CRC-32 and size its entry gives. Stored and deflated entries alone, no ZIP64, no
//! encryption: what Supermicro's zips use.

use std::io::Read;

use anyhow::{Context, Result, anyhow, bail, ensure};

const END: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

/// An entry of the central directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub flags: u16,
    /// 0, stored; 8, deflated.
    pub method: u16,
    pub crc: u32,
    pub compressed: u32,
    pub size: u32,
    /// Where its local header is.
    pub local: u32,
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let field = bytes.get(at..at + 2).ok_or_else(|| anyhow!("the zip ends inside a record, at {at}"))?;
    Ok(u16::from_le_bytes([field[0], field[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let field = bytes.get(at..at + 4).ok_or_else(|| anyhow!("the zip ends inside a record, at {at}"))?;
    Ok(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

/// The zip's entries, in its central directory's order.
pub fn entries(zip: &[u8]) -> Result<Vec<Entry>> {
    // The end record is 22 bytes, then a comment of up to 65,535.
    ensure!(zip.len() >= 22, "not a zip: {} bytes", zip.len());
    let lowest = zip.len().saturating_sub(22 + 0xFFFF);
    let end = (lowest..=zip.len() - 22)
        .rev()
        .find(|&at| u32_at(zip, at).ok() == Some(END))
        .ok_or_else(|| anyhow!("not a zip: no end of central directory record"))?;
    let count = usize::from(u16_at(zip, end + 10)?);
    let size = u32_at(zip, end + 12)? as usize;
    let offset = u32_at(zip, end + 16)? as usize;
    ensure!(count != 0xFFFF && offset != 0xFFFF_FFFF, "a ZIP64 archive, which this reader doesn't read");
    ensure!(offset + size <= end, "the zip's central directory runs past its end record");
    let mut entries = Vec::with_capacity(count);
    let mut at = offset;
    for _ in 0..count {
        ensure!(u32_at(zip, at)? == CENTRAL, "the zip's central directory has no entry at {at}");
        let name_len = usize::from(u16_at(zip, at + 28)?);
        let rest = usize::from(u16_at(zip, at + 30)?) + usize::from(u16_at(zip, at + 32)?);
        let name = zip
            .get(at + 46..at + 46 + name_len)
            .ok_or_else(|| anyhow!("the zip ends inside an entry's name, at {at}"))?;
        entries.push(Entry {
            name: String::from_utf8(name.to_vec())
                .with_context(|| format!("the zip's entry at {at} has a name that isn't UTF-8"))?,
            flags: u16_at(zip, at + 8)?,
            method: u16_at(zip, at + 10)?,
            crc: u32_at(zip, at + 16)?,
            compressed: u32_at(zip, at + 20)?,
            size: u32_at(zip, at + 24)?,
            local: u32_at(zip, at + 42)?,
        });
        at += 46 + name_len + rest;
    }
    Ok(entries)
}

/// The entry `name`, inflated, checked against its CRC-32 and size. An error for no such entry, or more than one.
pub fn read(zip: &[u8], name: &str) -> Result<Vec<u8>> {
    let entries = entries(zip)?;
    let found: Vec<&Entry> = entries.iter().filter(|entry| entry.name == name).collect();
    let [entry] = found[..] else {
        bail!("the zip has {} entries named {name}, not one", found.len());
    };
    ensure!(entry.flags & 1 == 0, "the zip's {name} is encrypted");
    let at = entry.local as usize;
    ensure!(u32_at(zip, at)? == LOCAL, "the zip's {name} has no local header at {at}");
    let start = at + 30 + usize::from(u16_at(zip, at + 26)?) + usize::from(u16_at(zip, at + 28)?);
    let data = zip
        .get(start..start + entry.compressed as usize)
        .ok_or_else(|| anyhow!("the zip's {name} runs past its end"))?;
    let bytes = match entry.method {
        0 => data.to_vec(),
        8 => {
            let mut bytes = Vec::with_capacity(entry.size as usize);
            flate2::read::DeflateDecoder::new(data)
                .read_to_end(&mut bytes)
                .with_context(|| format!("inflating the zip's {name}"))?;
            bytes
        }
        method => bail!("the zip's {name} is compressed by method {method}, neither stored nor deflated"),
    };
    ensure!(
        bytes.len() == entry.size as usize,
        "the zip's {name} inflates to {} bytes, not the {} its entry gives",
        bytes.len(),
        entry.size
    );
    let crc = crate::crc32(&bytes);
    ensure!(crc == entry.crc, "the zip's {name} has the CRC-32 {crc:08x}, not the {:08x} its entry gives", entry.crc);
    Ok(bytes)
}
