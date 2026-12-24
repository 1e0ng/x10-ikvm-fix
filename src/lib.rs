//! The BMC firmware of Supermicro's X10 boards, ATEN's 3.90 on an ASPEED AST2400, with its iKVM/HTML5 console fixed:
//!
//! - **Keys by position.** The viewer, Insyde's adaptation of noVNC 0.5, sends each character typed, as the browser's
//!   keyboard layout made it, as the US key that types it; the server's own layout then reads that key again, and text
//!   typed on any layout but US comes out garbled (Dvorak's S key types "o", sent as the O key, which Dvorak turns into
//!   "r"). The patched viewer sends the key pressed instead, by its place on the keyboard (`KeyboardEvent.code`), so the
//!   server's layout alone decides the character, as with a keyboard plugged into the server.
//! - **A picture that fits.** The viewer's page wrapped the console in Bootstrap's fixed 1170 px `container` and a
//!   `jumbotron` with 60 px of padding at each side, so a 1920 px picture began well right of the window's left edge, a
//!   blank band on its left, and ran past the window on its right; and each change of the server's resolution reset the
//!   picture to 100 %, whatever scale was chosen. The patched page starts it at the window's left edge, and keeps the
//!   scale across changes.
//! - **The whole picture on a phone**, or a tablet, as large as its window shows it, with the page's menu and virtual
//!   keyboard in reach of a finger, and a finger's place on the picture the server's. A desktop's page is as it was.
//! - **No dialog at each load** that the browser can't record the picture, which the viewer opened in any browser but
//!   Chrome.
//!
//! And with its update mended. 3.90 erases the flash that the BMC is running from; of a BMC short of memory, Linux has
//! thrown program code out by then, which is read from the flash again when it is needed, and the BMC dies half-way (the
//! README, "Why an update could kill the BMC"). **The patched update first holds the whole running system in memory**, or
//! else refuses, and erases nothing; whoever starts it.
//!
//! And with a web server of our own in place of lighttpd 1.4.32, of 2012, which speaks TLS 1.3 alone.
//!
//! The parts: [`zip`], Supermicro's zip read; [`image`], the 32 MiB SPI image, its index of images, each with its
//! CRC-32, and ATEN's footer; [`kernel`], the kernel's own table of the flash's partitions, which bounds the two
//! filesystems; [`cramfs`], a filesystem read and written again, unchanged files' compressed blocks kept as they are, so a
//! repack with no change is the same bytes; [`diff`], the unified diffs in patches/, applied strictly; [`library`], the
//! library every update goes through, changed to call the code that holds the system, whose source is the package in
//! hold/; [`webserver`], our web server, whose source is the package in webserver/; [`keys`], the key table checked
//! against the BMC's own keymap; [`served`], what the BMC serves compared with the image's files; [`patch`], the 3.90
//! image checked, patched and compared with the original, byte range by byte range;
//! [`commands`], `check` and `build`; [`live`] and [`preview`], the patch applied to what a running BMC serves, by a
//! proxy in front of it, to try the console before any flash; [`tls`] and [`bmc`], the BMC's web interface signed in to
//! over TLS you choose to trust; and [`flash`], the image put on the BMC as its own Firmware Update page does it.

pub mod bmc;
pub mod commands;
pub mod cramfs;
pub mod diff;
pub mod flash;
pub mod image;
pub mod kernel;
pub mod keys;
pub mod library;
pub mod live;
pub mod patch;
pub mod preview;
pub mod served;
#[cfg(feature = "testing")]
pub mod testing;
pub mod time;
pub mod tls;
pub mod webserver;
pub mod zip;

use sha2::{Digest, Sha256};

/// zlib's CRC-32 of `bytes`, as the image's index, cramfs, U-Boot's uImage header and zip compute it.
pub fn crc32(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// The SHA-256 of `bytes`, in lowercase hex.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `range` as the reports write it: `0x1700000-0x1f40000`, its end exclusive.
pub fn said(range: &std::ops::Range<usize>) -> String {
    format!("{:#09x}-{:#09x}", range.start, range.end)
}
