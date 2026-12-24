//! The running system held in memory while the flash it runs from is erased: what 3.90's update lacks (the README, "Why an
//! update could kill the BMC").
//!
//! The BMC runs from two compressed file systems, cramfs, in its flash, and its update erases them while it runs from
//! them. Linux keeps of a program only the pages it needs at the moment, and reads the others from the flash when they
//! are wanted, which after the erase gives nothing: the program dies, and on 23 Dec 2026 its main process did, 60 s into
//! the erase. cramfs reads its directories and its files alike through the page cache of the block device it is mounted
//! from. So with both devices' pages all in memory, and locked there, nothing the BMC may want is read from the flash
//! any more, whatever Linux threw out before or throws out after.
//!
//! [`hold`] does that in the process that is about to erase, which keeps its locks until it ends, and it ends in the
//! BMC's restart. If not all of it can be held, it says so, and nothing is erased (examples/bmc-hold.rs).
//!
//! Here is what it does, over a [`Kernel`] that is Linux on the BMC and a made-up one in the tests.

#![cfg_attr(not(test), no_std)]

/// A page of memory.
pub const PAGE: u32 = 4096;

/// The first word of a cramfs's superblock; its size in bytes is the second.
pub const CRAMFS: u32 = 0x28cd_3d45;

/// What must still be free once the system is held, for the update itself, the page that asks how far it is and the
/// connections it asks over: 4 MiB. The real one had 40.7 MB free as the erase of 23 Dec 2026 began, and holding both
/// file systems takes 22.7 MB.
pub const RESERVE: u32 = 4 << 20;

/// A file system the BMC runs from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSystem {
    /// `/`, on `/dev/mtdblock2`, the kernel's own argument (`root=`).
    Root,
    /// `/web`, the web server with its libraries, pages and CGIs, on `/dev/mtdblock4` (`/etc/init.d/00partition_check.sh`).
    Web,
}

/// Linux on the BMC, as far as [`hold`] asks it.
pub trait Kernel {
    /// The first two words of the device `of` is mounted from.
    fn superblock(&mut self, of: FileSystem) -> Option<[u32; 2]>;
    /// Keeps this process from being the one Linux ends when memory runs out: it maps more than any other, the
    /// uploaded image and now both file systems, so it would be the first.
    fn spare(&mut self) -> bool;
    /// Frees the pages of files that no process has mapped, so that [`Kernel::free`] counts what can be had.
    fn drop_caches(&mut self) -> bool;
    /// The free memory, in bytes.
    fn free(&mut self) -> Option<u32>;
    /// Reads the first `size` bytes of the device `of` is mounted from into memory and locks them there: whether every
    /// page of them is there.
    fn hold(&mut self, of: FileSystem, size: u32) -> bool;
}

/// Why nothing may be erased.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Refusal {
    /// A file system's superblock couldn't be read, or isn't a cramfs's of whole pages.
    Unread = 1,
    /// This process could be ended when memory runs out, which would leave the flash half erased.
    Unspared = 2,
    /// How much memory is free couldn't be told.
    Uncounted = 3,
    /// Too little memory is free to hold both and leave [`RESERVE`].
    Short = 4,
    /// Not every page of them is in memory and locked.
    Unheld = 5,
}

/// What [`hold`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// None if the running system is held, so that the flash may be erased.
    pub refusal: Option<Refusal>,
    /// The two file systems' size, in bytes: 0 if it wasn't read.
    pub size: u32,
    /// The memory that was free before they were read, in bytes: 0 if it wasn't asked.
    pub free: u32,
}

/// Holds both file systems the BMC runs from in memory. Anything that goes wrong is a refusal: then nothing may be
/// erased.
#[inline(always)]
pub fn hold(kernel: &mut impl Kernel) -> Outcome {
    let mut outcome = Outcome { refusal: None, size: 0, free: 0 };
    outcome.refusal = held(kernel, &mut outcome.size, &mut outcome.free).err();
    outcome
}

#[inline(always)]
fn held(kernel: &mut impl Kernel, size: &mut u32, free: &mut u32) -> Result<(), Refusal> {
    let root = size_of(kernel, FileSystem::Root)?;
    let web = size_of(kernel, FileSystem::Web)?;
    let both = root + web;
    *size = both;
    if !kernel.spare() {
        return Err(Refusal::Unspared);
    }
    if !kernel.drop_caches() {
        return Err(Refusal::Uncounted);
    }
    *free = kernel.free().ok_or(Refusal::Uncounted)?;
    if *free < both + RESERVE {
        return Err(Refusal::Short);
    }
    if kernel.hold(FileSystem::Root, root) && kernel.hold(FileSystem::Web, web) { Ok(()) } else { Err(Refusal::Unheld) }
}

/// The size of the cramfs `of`, in bytes, as its superblock gives it: whole pages, as mkcramfs pads it, and no more than
/// the flash's 32 MiB.
#[inline(always)]
fn size_of(kernel: &mut impl Kernel, of: FileSystem) -> Result<u32, Refusal> {
    match kernel.superblock(of) {
        Some([CRAMFS, size]) if size != 0 && size.is_multiple_of(PAGE) && size <= 32 << 20 => Ok(size),
        _ => Err(Refusal::Unread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3.90's root and web file systems, in bytes.
    const ROOT: u32 = 0xe8_c000;
    const WEB: u32 = 0x71_c000;

    /// A BMC on which everything works, but for what a test makes of it; and what was asked of it, in turn.
    struct Bmc {
        root: Option<[u32; 2]>,
        web: Option<[u32; 2]>,
        spares: bool,
        drops: bool,
        free: Option<u32>,
        holds: [bool; 2],
        asked: Vec<String>,
    }

    impl Default for Bmc {
        fn default() -> Bmc {
            Bmc {
                root: Some([CRAMFS, ROOT]),
                web: Some([CRAMFS, WEB]),
                spares: true,
                drops: true,
                free: Some(10_400 * PAGE),
                holds: [true; 2],
                asked: Vec::new(),
            }
        }
    }

    impl Kernel for Bmc {
        fn superblock(&mut self, of: FileSystem) -> Option<[u32; 2]> {
            self.asked.push(format!("superblock {of:?}"));
            if of == FileSystem::Root { self.root } else { self.web }
        }
        fn spare(&mut self) -> bool {
            self.asked.push("spare".to_string());
            self.spares
        }
        fn drop_caches(&mut self) -> bool {
            self.asked.push("drop_caches".to_string());
            self.drops
        }
        fn free(&mut self) -> Option<u32> {
            self.asked.push("free".to_string());
            self.free
        }
        fn hold(&mut self, of: FileSystem, size: u32) -> bool {
            self.asked.push(format!("hold {of:?} {size}"));
            self.holds[usize::from(of == FileSystem::Web)]
        }
    }

    /// Whether `bmc` was asked to hold anything.
    fn asked_to_hold(bmc: &Bmc) -> bool {
        bmc.asked.iter().any(|asked| asked.starts_with("hold"))
    }

    #[test]
    fn both_file_systems_are_held_whole_once_there_is_room_for_them() {
        let mut bmc = Bmc::default();
        let outcome = hold(&mut bmc);
        assert_eq!(outcome, Outcome { refusal: None, size: ROOT + WEB, free: 10_400 * PAGE });
        assert_eq!(
            bmc.asked,
            [
                "superblock Root",
                "superblock Web",
                "spare",
                "drop_caches",
                "free",
                "hold Root 15253504",
                "hold Web 7454720"
            ]
        );
    }

    #[test]
    fn too_little_memory_is_a_refusal_before_anything_is_read_into_it() {
        let need = ROOT + WEB + RESERVE;
        for (free, refusal) in [(need, None), (need - 1, Some(Refusal::Short)), (0, Some(Refusal::Short))] {
            let mut bmc = Bmc { free: Some(free), ..Bmc::default() };
            assert_eq!(hold(&mut bmc), Outcome { refusal, size: ROOT + WEB, free });
            assert_eq!(asked_to_hold(&bmc), refusal.is_none(), "{free} bytes free");
        }
    }

    #[test]
    fn a_file_system_not_held_whole_is_a_refusal() {
        for holds in [[false, true], [true, false], [false, false]] {
            let mut bmc = Bmc { holds, ..Bmc::default() };
            assert_eq!(hold(&mut bmc).refusal, Some(Refusal::Unheld), "{holds:?}");
        }
    }

    #[test]
    fn a_superblock_that_is_no_cramfs_of_whole_pages_is_a_refusal() {
        let bad = [
            None,
            Some([0xffff_ffff, 0xffff_ffff]),
            Some([CRAMFS, 0]),
            Some([CRAMFS, ROOT + 1]),
            Some([CRAMFS, (32 << 20) + PAGE]),
        ];
        for superblock in bad {
            for of in [FileSystem::Root, FileSystem::Web] {
                let mut bmc = Bmc::default();
                if of == FileSystem::Root {
                    bmc.root = superblock
                } else {
                    bmc.web = superblock
                }
                let outcome = hold(&mut bmc);
                assert_eq!(outcome, Outcome { refusal: Some(Refusal::Unread), size: 0, free: 0 }, "{superblock:x?}");
                assert!(!asked_to_hold(&bmc), "{superblock:x?}");
            }
        }
    }

    #[test]
    fn what_linux_refuses_is_a_refusal() {
        let bmcs = [
            (Bmc { spares: false, ..Bmc::default() }, Refusal::Unspared),
            (Bmc { drops: false, ..Bmc::default() }, Refusal::Uncounted),
            (Bmc { free: None, ..Bmc::default() }, Refusal::Uncounted),
        ];
        for (mut bmc, refusal) in bmcs {
            assert_eq!(hold(&mut bmc).refusal, Some(refusal));
            assert!(!asked_to_hold(&bmc), "{refusal:?}");
        }
    }
}
