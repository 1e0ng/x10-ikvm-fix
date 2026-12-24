//! `bmc_hold::hold` on the BMC itself: ARM machine code for `/lib/libipmi.so` of 3.90, whose `process_image` every update
//! goes through, the web page's, IPMI's, Redfish's and `/bin/fw_update`'s. `process_image` calls [`enter`] in place of its
//! first erase, `erase_Symbol`; x10-ikvm-fix puts both there (../src/library.rs).
//!
//! Built as nothing but its bytes, for the one address it is put at (link.ld), with no library and no memory of its own:
//! it asks Linux itself, and calls two of libipmi.so's functions. The bytes are kept in the repository, code.arm, so that
//! the firmware is built without this target. On any other machine the program builds them:
//!
//!     cargo run -p bmc-hold --example bmc-hold             # code.arm written again, after a change here
//!     cargo run -p bmc-hold --example bmc-hold -- check    # code.arm is what the source builds, as tests/code.rs asks
//!
//! It is an example in name alone: so `cargo install --git` finds one program in this repository, x10-ikvm-fix.

#![cfg_attr(target_arch = "arm", no_std, no_main)]

#[cfg(not(target_arch = "arm"))]
fn main() -> std::process::ExitCode {
    let check = std::env::args().nth(1).as_deref() == Some("check");
    match builder::code().and_then(|code| builder::keep(&code, check)) {
        Ok(done) => {
            println!("{done}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// The machine code built, by the one Rust that code.arm was built by, so that only a change of the source changes it.
#[cfg(not(target_arch = "arm"))]
mod builder {
    use std::path::Path;
    use std::process::Command;

    const RUST: &str = "1.99.1";
    const TARGET: &str = "armv5te-unknown-linux-musleabi";
    const HERE: &str = env!("CARGO_MANIFEST_DIR");

    pub fn code() -> Result<Vec<u8>, String> {
        // A folder of its own, as the cargo that runs this may be building in the workspace's.
        let folder = Path::new(HERE).join("../target/bmc-hold");
        let built = Command::new("rustup")
            .args(["run", RUST, "cargo", "build", "--locked", "--profile", "hold", "--target", TARGET])
            .args(["-p", "bmc-hold", "--example", "bmc-hold", "--target-dir"])
            .arg(&folder)
            .current_dir(HERE)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .output()
            .map_err(|error| format!("NOT OK rustup doesn't run: {error}"))?;
        if !built.status.success() {
            return Err(format!(
                "NOT OK the code doesn't build (once: `rustup toolchain install {RUST} --profile minimal --target {TARGET}`):\n{}",
                String::from_utf8_lossy(&built.stderr)
            ));
        }
        let path = folder.join(TARGET).join("hold/examples/bmc-hold");
        std::fs::read(&path).map_err(|error| format!("NOT OK {}: {error}", path.display()))
    }

    /// `code` written to code.arm, or, to `check`, compared with it.
    pub fn keep(code: &[u8], check: bool) -> Result<String, String> {
        let kept = Path::new(HERE).join("code.arm");
        let said = |error| format!("NOT OK {}: {error}", kept.display());
        if !check {
            std::fs::write(&kept, code).map_err(said)?;
            return Ok(format!("wrote {}, {} bytes", kept.display(), code.len()));
        }
        if std::fs::read(&kept).map_err(said)? != code {
            return Err("NOT OK code.arm isn't what the source builds: `cargo run -p bmc-hold --example bmc-hold` writes it again".into());
        }
        Ok(format!("ok code.arm is what the source builds with Rust {RUST}, {} bytes", code.len()))
    }
}

#[cfg(target_arch = "arm")]
mod bmc {
    use bmc_hold::{FileSystem, Kernel, PAGE, hold};
    use core::arch::{asm, global_asm};
    use core::ffi::{CStr, c_char};
    use core::mem::MaybeUninit;

    // process_image has r4 on its library's global offset table, and its frame is 8 bytes and r4 to r8 with the return
    // address. With the system held, the erase it wanted goes on, and returns to it. With a refusal, the progress byte
    // the update page's CGI reads becomes 255, as UtilFWUpdate sets it for its own failures, and process_image returns
    // to its caller, each of which then restarts the BMC, whole as it was.
    global_asm!(
        ".section .text.enter, \"ax\", %progbits",
        ".globl enter",
        ".type enter, %function",
        "enter:",
        "push {{r4, lr}}",
        "bl held",
        "cmp r0, #0",
        "pop {{r4, lr}}",
        "bne erase_Symbol",
        "add r3, r4, #0x1c00",
        "ldr r3, [r3, #0x80]",
        "ldr r3, [r3]",
        "add r3, r3, #0x2000",
        "mvn r0, #0",
        "strb r0, [r3, #0xec6]",
        "add sp, sp, #8",
        "pop {{r4, r5, r6, r7, r8, pc}}",
        ".size enter, . - enter",
    );

    unsafe extern "C" {
        /// libipmi.so's own: printf to the BMC's serial console.
        fn console_log(format: *const c_char, ...);
    }

    /// Whether the running system is held, so that the flash may be erased; said on the BMC's serial console.
    #[unsafe(no_mangle)]
    extern "C" fn held() -> bool {
        let outcome = hold(&mut Linux);
        let refusal = outcome.refusal.map_or(0, |refusal| refusal as u32);
        // SAFETY: the format takes the three numbers given.
        unsafe {
            console_log(
                c"fw update: system held in memory before the erase: refusal %d, %d bytes, %d free\n".as_ptr(),
                refusal,
                outcome.size,
                outcome.free,
            )
        };
        refusal == 0
    }

    unsafe extern "C" {
        /// Nowhere: no path to a panic may be left, or the linker says so.
        fn a_panic_is_left() -> !;
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        // SAFETY: never linked.
        unsafe { a_panic_is_left() }
    }

    /// Linux's calls, by their numbers on ARM.
    const READ: usize = 3;
    const WRITE: usize = 4;
    const OPEN: usize = 5;
    const CLOSE: usize = 6;
    const SYSINFO: usize = 116;
    const MLOCK: usize = 150;
    const MMAP2: usize = 192;
    const MINCORE: usize = 219;

    const O_RDONLY: usize = 0;
    const O_WRONLY: usize = 1;
    const PROT_READ: usize = 1;
    const MAP_SHARED: usize = 1;

    /// Asks Linux: its answer, or its error, -1 to -4095.
    #[inline(never)]
    unsafe extern "C" fn ask(a: usize, b: usize, c: usize, call: usize, d: usize, e: usize) -> isize {
        let answer: isize;
        // SAFETY: the caller's.
        unsafe {
            asm!("svc #0", in("r7") call, inlateout("r0") a => answer, in("r1") b, in("r2") c, in("r3") d, in("r4") e,
                in("r5") 0, options(nostack))
        };
        answer
    }

    fn is_error(answer: isize) -> bool {
        (-4095..0).contains(&answer)
    }

    fn open(path: &CStr, how: usize) -> Option<usize> {
        // SAFETY: a path that ends in a zero.
        let file = unsafe { ask(path.as_ptr() as usize, how, 0, OPEN, 0, 0) };
        (!is_error(file)).then_some(file as usize)
    }

    fn close(file: usize) {
        // SAFETY: a file of this process's own.
        unsafe { ask(file, 0, 0, CLOSE, 0, 0) };
    }

    /// Whether `text` was written whole to the file at `path`, one of /proc's.
    fn write(path: &CStr, text: &[u8]) -> bool {
        let Some(file) = open(path, O_WRONLY) else {
            return false;
        };
        // SAFETY: `text` is there to its length.
        let written = unsafe { ask(file, text.as_ptr() as usize, text.len(), WRITE, 0, 0) };
        close(file);
        written == text.len() as isize
    }

    fn device(of: FileSystem) -> &'static CStr {
        match of {
            FileSystem::Root => c"/dev/mtdblock2",
            FileSystem::Web => c"/dev/mtdblock4",
        }
    }

    struct Linux;

    impl Kernel for Linux {
        fn superblock(&mut self, of: FileSystem) -> Option<[u32; 2]> {
            let file = open(device(of), O_RDONLY)?;
            let mut words = MaybeUninit::<[u32; 2]>::uninit();
            // SAFETY: 8 bytes, which `words` has room for.
            let read = unsafe { ask(file, words.as_mut_ptr() as usize, 8, READ, 0, 0) };
            close(file);
            // SAFETY: all 8 were read.
            (read == 8).then(|| unsafe { words.assume_init() })
        }

        fn spare(&mut self) -> bool {
            write(c"/proc/self/oom_adj", b"-17")
        }

        fn drop_caches(&mut self) -> bool {
            write(c"/proc/sys/vm/drop_caches", b"1")
        }

        fn free(&mut self) -> Option<u32> {
            // struct sysinfo, 64 bytes: its sixth word is the free memory, in units of its 14th's bytes, 1 here.
            let mut info = MaybeUninit::<[u32; 16]>::uninit();
            // SAFETY: Linux writes the 64 bytes `info` has room for.
            let answer = unsafe { ask(info.as_mut_ptr() as usize, 0, 0, SYSINFO, 0, 0) };
            // SAFETY: written, as Linux answered 0.
            (answer == 0).then(|| unsafe { info.assume_init_ref()[5] })
        }

        fn hold(&mut self, of: FileSystem, size: u32) -> bool {
            let Some(file) = open(device(of), O_RDONLY) else {
                return false;
            };
            // SAFETY: a mapping of its own, to read only, wherever Linux has room.
            let at = unsafe { ask(0, size as usize, PROT_READ, MMAP2, MAP_SHARED, file) };
            close(file);
            // SAFETY: the mapping just made.
            if is_error(at) || unsafe { ask(at as usize, size as usize, 0, MLOCK, 0, 0) } != 0 {
                return false;
            }
            let mut page = at as usize;
            let end = page + size as usize;
            while page < end {
                let mut there = 0u8;
                let answer = (&raw mut there) as usize;
                // SAFETY: one page of the mapping, whose answer is one byte.
                if unsafe { ask(page, PAGE as usize, answer, MINCORE, 0, 0) } != 0 || there & 1 == 0 {
                    return false;
                }
                page += PAGE as usize;
            }
            true
        }
    }
}
