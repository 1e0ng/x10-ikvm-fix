//! The console: a WebSocket on any address, tunnelled to the console server on the BMC itself, as mod_websocket does it
//! for WebSocket's version 13. What the client's frames hold goes to the console as it is, and what the console sends
//! goes back in binary frames.

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use ring::digest;

use crate::client::{Client, Got, PIECE};
use crate::request::Request;
use crate::sys::{self, Interest, READABLE, WRITABLE};
use crate::text::base64;

const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

/// Whether `request` asks for a WebSocket.
pub fn asked(request: &Request) -> bool {
    let upgrade = request.field("Upgrade").is_some_and(|value| value.eq_ignore_ascii_case(b"websocket"));
    request.method == "GET" && upgrade && request.lists("Connection", "upgrade")
}

/// The head that takes the WebSocket `request` asks for, or the status that refuses it. mod_websocket takes none
/// without an Origin, which every browser sends.
pub fn accepted(request: &Request) -> Result<String, u16> {
    let key = request.field("Sec-WebSocket-Key").ok_or(400u16)?;
    let origin = request.field("Origin").or_else(|| request.field("Sec-WebSocket-Origin"));
    if origin.is_none() || request.field("Sec-WebSocket-Version") != Some(b"13") {
        return Err(400);
    }
    let whole = [key, b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"].concat();
    let accept = base64(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &whole).as_ref());
    Ok(format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    ))
}

/// A frame's head for `length` bytes, unmasked, as a server sends them.
fn frame(kind: u8, length: usize) -> Vec<u8> {
    let mut head = vec![0x80 | kind];
    match (u8::try_from(length), u16::try_from(length)) {
        (Ok(length), _) if length < 126 => head.push(length),
        (_, Ok(length)) => {
            head.push(126);
            head.extend_from_slice(&length.to_be_bytes());
        }
        _ => {
            head.push(127);
            head.extend_from_slice(&(length as u64).to_be_bytes());
        }
    }
    head
}

/// The client's frames taken apart as they come. A message's text is handed on as it arrives, so a frame may be of any
/// size.
#[derive(Default)]
struct Frames {
    /// A frame's head so far, or a control frame's text.
    held: Vec<u8>,
    kind: u8,
    mask: [u8; 4],
    /// How much of the frame's text is to come, and how much of it has been.
    left: u64,
    done: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Said {
    Ping(Vec<u8>),
    Close(Vec<u8>),
    /// Something a client never sends.
    Nonsense,
}

impl Frames {
    /// Adds what the frames in `bytes` hold for the console to `text`, and what they say to this server to `said`.
    fn read(&mut self, mut bytes: &[u8], text: &mut Vec<u8>, said: &mut Vec<Said>) {
        while !bytes.is_empty() || self.left == 0 && self.kind != 0 {
            if self.kind == 0 {
                self.held.push(bytes[0]);
                bytes = &bytes[1..];
                if !self.head() {
                    said.push(Said::Nonsense);
                    return;
                }
                continue;
            }
            let count = bytes.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
            let to = if self.kind >= CLOSE { &mut self.held } else { &mut *text };
            to.extend(bytes[..count].iter().enumerate().map(|(at, byte)| byte ^ self.mask[(self.done + at) % 4]));
            (self.left, self.done, bytes) = (self.left - count as u64, (self.done + count) % 4, &bytes[count..]);
            if self.left == 0 {
                let held = std::mem::take(&mut self.held);
                match std::mem::take(&mut self.kind) {
                    CLOSE => said.push(Said::Close(held)),
                    PING => said.push(Said::Ping(held)),
                    _ => {}
                }
            }
        }
    }

    /// Reads the head held so far once it is whole: whether it makes sense.
    fn head(&mut self) -> bool {
        let [first, second, rest @ ..] = self.held.as_slice() else { return true };
        let long = match second & 0x7f {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        // No extension was agreed on, and a client masks every frame.
        if first & 0x70 != 0 || second & 0x80 == 0 {
            return false;
        }
        if rest.len() < long + 4 {
            return true;
        }
        let kind = first & 0x0f;
        let length = if long == 0 {
            u64::from(second & 0x7f)
        } else {
            rest[..long].iter().fold(0, |length, byte| length << 8 | u64::from(*byte))
        };
        let sound = matches!(kind, 0..=2) || matches!(kind, CLOSE | PING | PONG) && length < 126 && first & 0x80 != 0;
        self.mask.copy_from_slice(&rest[long..long + 4]);
        // A message's later frames are number 0, which here stands for no frame at all.
        (self.kind, self.left, self.done) = (if kind == 0 { BINARY } else { kind }, length, 0);
        self.held.clear();
        sound
    }
}

/// Carries both ways until one side ends it. Neither side is waited for while the other has something: a console that
/// is busy sending the screen doesn't read the keys, and would never go on if this server waited for it to.
pub fn tunnel(client: &mut Client, console: &TcpStream) -> io::Result<()> {
    console.set_nonblocking(true)?;
    let (mut frames, mut keys, mut said) = (Frames::default(), Vec::new(), Vec::new());
    let mut screen = vec![0; PIECE];
    let taken = std::mem::take(&mut client.input);
    frames.read(&taken, &mut keys, &mut said);
    loop {
        for said in said.drain(..) {
            match said {
                Said::Ping(text) => client.queue(&[frame(PONG, text.len()), text].concat())?,
                Said::Close(text) => {
                    client.queue(&[frame(CLOSE, text.len()), text].concat())?;
                    return client.flush();
                }
                Said::Nonsense => {
                    // 1002, a protocol error.
                    client.queue(&[frame(CLOSE, 2), vec![0x03, 0xea]].concat())?;
                    client.flush()?;
                    return Err(io::Error::new(ErrorKind::InvalidData, "a WebSocket's frame that makes no sense"));
                }
            }
        }
        while !keys.is_empty() {
            match (&mut &*console).write(&keys) {
                Ok(count) => drop(keys.drain(..count)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let mut idle = true;
        if keys.is_empty() {
            match client.read_ready()? {
                Got::End => return Ok(()),
                Got::Some => {
                    let taken = std::mem::take(&mut client.input);
                    frames.read(&taken, &mut keys, &mut said);
                    idle = false;
                }
                Got::Nothing => {}
            }
        }
        if client.push()? {
            match (&mut &*console).read(&mut screen) {
                Ok(0) => {
                    // The console has ended: the client is told, and has a moment to say so too.
                    client.queue(&frame(CLOSE, 0))?;
                    client.flush()?;
                    client.fill(Instant::now() + Duration::from_secs(2))?;
                    return Ok(());
                }
                Ok(count) => {
                    client.queue(&frame(BINARY, count))?;
                    client.queue(&screen[..count])?;
                    client.push()?;
                    idle = false;
                }
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(error) => return Err(error),
            }
        }
        if idle && said.is_empty() {
            let from_client = if keys.is_empty() { READABLE } else { 0 };
            let to_client = if client.unsent() { WRITABLE } else { 0 };
            let from_console = if client.unsent() { 0 } else { READABLE };
            let to_console = if keys.is_empty() { 0 } else { WRITABLE };
            let mut interests = [
                Interest::new(client.fd(), from_client | to_client),
                Interest::new(console.as_raw_fd(), from_console | to_console),
            ];
            sys::wait(&mut interests, Duration::from_secs(60))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(first: u8, text: &[u8]) -> Vec<u8> {
        let mask = [1, 2, 3, 250];
        let mut bytes = frame(0, text.len());
        bytes[0] = first;
        bytes[1] |= 0x80;
        bytes.extend_from_slice(&mask);
        bytes.extend(text.iter().zip(mask.iter().cycle()).map(|(byte, mask)| byte ^ mask));
        bytes
    }

    #[test]
    fn frames_are_read_however_they_are_cut() {
        let long: Vec<u8> = (0..70_000u32).map(|number| number as u8).collect();
        let mut bytes = masked(0x02, b"in ");
        bytes.extend(masked(0x89, b"ping"));
        bytes.extend(masked(0x80, b"parts"));
        bytes.extend(masked(0x81, b""));
        bytes.extend(masked(0x82, &long[..300]));
        bytes.extend(masked(0x82, &long));
        bytes.extend(masked(0x88, b"\x03\xe8bye"));
        let text = [b"in parts", &long[..300], &long[..]].concat();
        for size in [1, 2, 3, 7, 1000, bytes.len()] {
            let (mut frames, mut keys, mut said) = (Frames::default(), Vec::new(), Vec::new());
            for piece in bytes.chunks(size) {
                frames.read(piece, &mut keys, &mut said);
            }
            assert!(keys == text, "in pieces of {size}");
            assert_eq!(said, [Said::Ping(b"ping".to_vec()), Said::Close(b"\x03\xe8bye".to_vec())]);
        }
    }

    #[test]
    fn what_no_client_sends_is_refused() {
        for bytes in [
            vec![0x82, 0x01, 0x00],
            masked(0xc2, b"x"),
            masked(0x83, b"x"),
            masked(0x09, b"x"),
            masked(0x89, &[0; 126]),
        ] {
            let (mut keys, mut said) = (Vec::new(), Vec::new());
            Frames::default().read(&bytes, &mut keys, &mut said);
            assert_eq!(said.first(), Some(&Said::Nonsense), "{bytes:?}");
        }
    }

    #[test]
    fn a_handshake_is_answered_as_by_the_firmware_s_module() {
        let head = |fields: &str| {
            let text = format!(
                "GET / HTTP/1.1\r\nHost: a\r\nConnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\n{fields}\r\n\r\n"
            );
            Request::parse(text.as_bytes()).unwrap()
        };
        let key = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13";
        let whole = head(&format!("{key}\r\nOrigin: https://a"));
        assert!(asked(&whole));
        assert!(accepted(&whole).unwrap().contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        assert_eq!(accepted(&head(key)), Err(400), "no Origin");
        assert_eq!(accepted(&head("Sec-WebSocket-Version: 13\r\nOrigin: https://a")), Err(400), "no key");
        assert_eq!(accepted(&head("Sec-WebSocket-Key: x\r\nOrigin: https://a")), Err(400), "no version");
        assert!(!asked(&Request::parse(b"GET / HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\n\r\n").unwrap()));
    }

    #[test]
    fn lengths_take_one_byte_three_or_nine() {
        assert_eq!(frame(BINARY, 12), [0x82, 12]);
        assert_eq!(frame(BINARY, 126), [0x82, 126, 0, 126]);
        assert_eq!(frame(BINARY, 65_536), [0x82, 127, 0, 0, 0, 0, 0, 1, 0, 0]);
    }
}
