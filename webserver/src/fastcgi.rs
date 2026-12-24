//! The firmware's FastCGI program, /bin/index.fcgi, which answers all of Redfish: one process, which this server starts
//! as mod_fastcgi does, listening on a unix socket that is its standard input. One left by a server that was killed is
//! used as it is, and one that is gone is started again.

use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::client::{Got, PIECE};
use crate::log;
use crate::program::{Program, Variables};
use crate::sys;
use crate::unpoisoned;

pub const BEGIN_REQUEST: u8 = 1;
pub const END_REQUEST: u8 = 3;
pub const PARAMS: u8 = 4;
pub const STDIN: u8 = 5;
pub const STDOUT: u8 = 6;
pub const STDERR: u8 = 7;

/// Adds a record of `kind` with `content`, at most 65,535 bytes, to `to`. This server's requests are all number 1: each
/// has a connection of its own.
pub fn record(to: &mut Vec<u8>, kind: u8, content: &[u8]) {
    let [high, low] = (content.len() as u16).to_be_bytes();
    to.extend_from_slice(&[1, kind, 0, 1, high, low, 0, 0]);
    to.extend_from_slice(content);
}

/// `variables` as FastCGI writes them: each name's length and its value's, in one byte or four, then both.
pub fn parameters(variables: &Variables) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, value) in variables {
        for length in [name.len(), value.len()] {
            match u8::try_from(length) {
                Ok(length) if length < 128 => bytes.push(length),
                _ => bytes.extend_from_slice(&(length as u32 | 1 << 31).to_be_bytes()),
            }
        }
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(value);
    }
    bytes
}

/// Records taken apart as they come, in whatever pieces.
#[derive(Default)]
pub struct Records {
    head: [u8; 8],
    have: usize,
    content: usize,
    padding: usize,
}

impl Records {
    /// Hands each piece of a record's content in `bytes` to `each` with the record's kind, and an empty piece for a
    /// record that has none.
    pub fn read(&mut self, mut bytes: &[u8], mut each: impl FnMut(u8, &[u8])) {
        while !bytes.is_empty() {
            if self.have < 8 {
                let count = bytes.len().min(8 - self.have);
                self.head[self.have..self.have + count].copy_from_slice(&bytes[..count]);
                self.have += count;
                bytes = &bytes[count..];
                if self.have == 8 {
                    self.content = usize::from(u16::from_be_bytes([self.head[4], self.head[5]]));
                    self.padding = usize::from(self.head[6]);
                    if self.content == 0 {
                        each(self.head[1], b"");
                    }
                }
            } else if self.content > 0 {
                let count = bytes.len().min(self.content);
                each(self.head[1], &bytes[..count]);
                self.content -= count;
                bytes = &bytes[count..];
            } else {
                let count = bytes.len().min(self.padding);
                self.padding -= count;
                bytes = &bytes[count..];
            }
            if self.have == 8 && self.content == 0 && self.padding == 0 {
                self.have = 0;
            }
        }
    }
}

/// One request to the FastCGI program.
pub struct Exchange {
    stream: UnixStream,
    given: Vec<u8>,
    records: Records,
    /// The program has said that its answer is over.
    over: bool,
}

impl Exchange {
    pub fn new(stream: UnixStream, variables: &Variables) -> Exchange {
        let mut given = Vec::new();
        // The role of a responder, and no wish to keep the connection.
        record(&mut given, BEGIN_REQUEST, &[0, 1, 0, 0, 0, 0, 0, 0]);
        // A request's head is at most 16 KB, so one record always holds them all.
        record(&mut given, PARAMS, &parameters(variables));
        record(&mut given, PARAMS, b"");
        Exchange { stream, given, records: Records::default(), over: false }
    }
}

impl Program for Exchange {
    fn output(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    fn waits(&self) -> Option<RawFd> {
        (!self.given.is_empty()).then(|| self.stream.as_raw_fd())
    }

    fn give(&mut self, body: &[u8]) {
        record(&mut self.given, STDIN, body);
    }

    fn end_of_body(&mut self) {
        record(&mut self.given, STDIN, b"");
    }

    fn push(&mut self) -> io::Result<()> {
        while !self.given.is_empty() {
            match self.stream.write(&self.given) {
                Ok(count) => drop(self.given.drain(..count)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // It may have answered without wanting the whole body. If it hasn't, its answer's end says so.
                Err(error) if error.kind() == ErrorKind::BrokenPipe => self.given.clear(),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn read(&mut self, printed: &mut Vec<u8>) -> io::Result<Got> {
        if self.over {
            return Ok(Got::End);
        }
        let mut piece = vec![0; PIECE];
        let count = loop {
            match self.stream.read(&mut piece) {
                Ok(0) => return Err(io::Error::new(ErrorKind::ConnectionReset, "it broke off its answer")),
                Ok(count) => break count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(Got::Nothing),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        };
        self.records.read(&piece[..count], |kind, content| match kind {
            STDOUT => printed.extend_from_slice(content),
            STDERR if !content.is_empty() => {
                log::say(format_args!("the FastCGI program: {}", String::from_utf8_lossy(content)))
            }
            END_REQUEST => self.over = true,
            _ => {}
        });
        Ok(Got::Some)
    }

    fn gone(&mut self) -> io::Result<bool> {
        Ok(false)
    }
}

/// How long after a start the next one may follow.
const PAUSE: Duration = Duration::from_secs(1);

/// The FastCGI program's process.
pub struct FastCgi {
    socket: PathBuf,
    program: PathBuf,
    process: Mutex<Process>,
}

#[derive(Default)]
struct Process {
    /// The one this server started. Nothing for one left by a server before it.
    child: Option<Child>,
    started: Option<Instant>,
}

impl FastCgi {
    pub fn new(socket: &Path, program: &Path) -> FastCgi {
        FastCgi { socket: socket.to_path_buf(), program: program.to_path_buf(), process: Mutex::default() }
    }

    /// A connection to the program, which is started first if it doesn't run.
    pub fn connect(&self) -> io::Result<UnixStream> {
        if let Ok(stream) = sys::connect_unix(&self.socket) {
            return Ok(stream);
        }
        let mut process = unpoisoned(&self.process);
        // Another request may have started it while this one waited.
        let error = match sys::connect_unix(&self.socket) {
            Ok(stream) => return Ok(stream),
            Err(error) => error,
        };
        // Some addresses kill it (3.90 aborts at `/x.fcgi`), so it is started again whenever it is gone, but only once a
        // second, as by lighttpd: whoever needs it waits that long, and one that can't start doesn't take the processor.
        if let Some(started) = process.started {
            std::thread::sleep(PAUSE.saturating_sub(started.elapsed()));
        }
        if let Some(mut child) = process.child.take() {
            // It has ended, or it runs and takes nothing any more: `WouldBlock`, its queue of 128 full.
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            log::say(format_args!("the FastCGI program is started again: {} ({error})", child.wait()?));
        }
        process.started = Some(Instant::now());
        process.child = Some(self.start()?);
        sys::connect_unix(&self.socket)
    }

    fn start(&self) -> io::Result<Child> {
        match std::fs::remove_file(&self.socket) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = OwnedFd::from(UnixListener::bind(&self.socket)?);
        let mut command = Command::new(&self.program);
        command.stdin(Stdio::from(listener)).stdout(Stdio::null()).stderr(Stdio::null());
        command.current_dir(self.program.parent().unwrap_or(Path::new("/")));
        // mod_fastcgi adds it for PHP to whatever it starts, on top of the server's own variables.
        command.env("PHP_FCGI_CHILDREN", "1");
        sys::prepare(&mut command, false);
        command.spawn().map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", self.program.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_take_one_byte_or_four() {
        let variables = vec![(b"A".to_vec(), b"bc".to_vec()), (b"D".to_vec(), vec![b'e'; 200])];
        let bytes = parameters(&variables);
        assert_eq!(&bytes[..5], b"\x01\x02Abc");
        assert_eq!(&bytes[5..12], b"\x01\x80\0\0\xc8De");
        assert_eq!(bytes.len(), 5 + 5 + 1 + 200);
    }

    #[test]
    fn records_are_read_however_they_are_cut() {
        let mut bytes = Vec::new();
        record(&mut bytes, STDOUT, b"hello ");
        bytes.extend_from_slice(&[1, STDOUT, 0, 1, 0, 5, 3, 0]);
        bytes.extend_from_slice(b"worldpad");
        record(&mut bytes, STDOUT, b"");
        record(&mut bytes, END_REQUEST, &[0; 8]);
        for size in 1..=bytes.len() {
            let (mut records, mut text, mut ends) = (Records::default(), Vec::new(), 0);
            for piece in bytes.chunks(size) {
                records.read(piece, |kind, content| match kind {
                    STDOUT => text.extend_from_slice(content),
                    END_REQUEST => ends += content.len(),
                    other => panic!("a record of kind {other}"),
                });
            }
            assert_eq!((text.as_slice(), ends), (&b"hello world"[..], 8), "in pieces of {size}");
        }
    }
}
