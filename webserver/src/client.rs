//! A client's connection, plain or TLS, read and written without ever waiting unless asked to, and then never for longer
//! than said. One thread serves one connection, and while a program or the console is at work it has to listen to both.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::ServerConnection;

use crate::sys::{self, Interest, READABLE, WRITABLE};

/// What is read, and what is sent, at once: TLS's largest record.
pub const PIECE: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Got {
    Some,
    Nothing,
    End,
}

pub struct Client {
    socket: Arc<TcpStream>,
    tls: Option<Box<ServerConnection>>,
    /// What has come from the client and nobody has taken yet.
    pub input: Vec<u8>,
    /// What is to go to the client.
    output: Vec<u8>,
    /// How long the client may take for one piece of an answer, or for a piece of its body.
    patience: Duration,
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(ErrorKind::TimedOut, what)
}

fn passing(error: &io::Error) -> bool {
    error.kind() == ErrorKind::Interrupted
}

impl Client {
    pub fn new(socket: Arc<TcpStream>, tls: Option<ServerConnection>, patience: Duration) -> io::Result<Client> {
        socket.set_nonblocking(true)?;
        // Every answer is written whole, so waiting to fill a packet would only delay it.
        socket.set_nodelay(true)?;
        Ok(Client { socket, tls: tls.map(Box::new), input: Vec::new(), output: Vec::new(), patience })
    }

    pub fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    pub fn socket(&self) -> &TcpStream {
        &self.socket
    }

    /// Waits until the socket is ready for `events`, until `end` at the latest: whether it is.
    fn wait(&self, events: i16, end: Instant) -> io::Result<bool> {
        let left = end.saturating_duration_since(Instant::now());
        Ok(!left.is_zero() && sys::wait(&mut [Interest::new(self.fd(), events)], left)? > 0)
    }

    /// TLS's handshake, `within` at most.
    pub fn handshake(&mut self, within: Duration) -> io::Result<()> {
        let end = Instant::now() + within;
        let handshaking = |client: &Client| client.tls.as_ref().is_some_and(|tls| tls.is_handshaking());
        while handshaking(self) {
            self.push()?;
            if !handshaking(self) {
                break;
            }
            match self.read_ready()? {
                Got::End => return Err(ErrorKind::UnexpectedEof.into()),
                Got::Some => {}
                Got::Nothing => {
                    let events = if self.unsent() { READABLE | WRITABLE } else { READABLE };
                    if !self.wait(events, end)? {
                        return Err(timed_out("the TLS handshake took too long"));
                    }
                }
            }
        }
        self.flush()
    }

    /// Takes what has come into [`Client::input`], at most a piece, without waiting.
    pub fn read_ready(&mut self) -> io::Result<Got> {
        let had = self.input.len();
        self.input.resize(had + PIECE, 0);
        let result = self.read_into(had);
        self.input.truncate(had + if let Ok((_, count)) = &result { *count } else { 0 });
        if had == 0 && self.input.is_empty() {
            // An idle connection keeps no buffer.
            self.input = Vec::new();
        }
        Ok(result?.0)
    }

    fn read_into(&mut self, at: usize) -> io::Result<(Got, usize)> {
        loop {
            let Some(tls) = &mut self.tls else {
                match (&*self.socket).read(&mut self.input[at..]) {
                    Ok(0) => return Ok((Got::End, 0)),
                    Ok(count) => return Ok((Got::Some, count)),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok((Got::Nothing, 0)),
                    Err(error) if passing(&error) => continue,
                    Err(error) => return Err(error),
                }
            };
            match tls.reader().read(&mut self.input[at..]) {
                Ok(0) => return Ok((Got::End, 0)),
                Ok(count) => return Ok((Got::Some, count)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok((Got::End, 0)),
                Err(error) => return Err(error),
            }
            match tls.read_tls(&mut &*self.socket) {
                Ok(0) => return Ok((Got::End, 0)),
                Ok(_) => {
                    if let Err(error) = tls.process_new_packets() {
                        // TLS's alert says why, as far as it goes out at once.
                        let _ = tls.write_tls(&mut &*self.socket);
                        return Err(io::Error::new(ErrorKind::InvalidData, error));
                    }
                    if tls.is_handshaking() {
                        return Ok((Got::Some, 0));
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok((Got::Nothing, 0)),
                Err(error) if passing(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Waits for more of what the client sends, until `end` at the latest: `Nothing` when that has passed.
    pub fn fill(&mut self, end: Instant) -> io::Result<Got> {
        loop {
            match self.read_ready()? {
                Got::Nothing if !self.wait(READABLE, end)? => return Ok(Got::Nothing),
                Got::Nothing => {}
                got => return Ok(got),
            }
        }
    }

    /// Whether anything waits to be sent.
    pub fn unsent(&self) -> bool {
        !self.output.is_empty() || self.tls.as_ref().is_some_and(|tls| tls.wants_write())
    }

    /// Sends what is queued as far as the socket takes it without waiting: whether it is all gone.
    pub fn push(&mut self) -> io::Result<bool> {
        loop {
            let wrote = match &mut self.tls {
                Some(tls) if tls.wants_write() => tls.write_tls(&mut &*self.socket),
                _ if self.output.is_empty() => {
                    self.output = Vec::new();
                    return Ok(true);
                }
                Some(tls) => {
                    let count = tls.writer().write(&self.output[..self.output.len().min(PIECE)])?;
                    self.output.drain(..count);
                    continue;
                }
                None => (&*self.socket).write(&self.output).inspect(|count| {
                    self.output.drain(..*count);
                }),
            };
            match wrote {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(error) if passing(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Queues `bytes`, sending what is queued once it is a piece.
    pub fn queue(&mut self, bytes: &[u8]) -> io::Result<()> {
        for piece in bytes.chunks(PIECE) {
            if self.output.len() + piece.len() > PIECE {
                self.flush()?;
            }
            self.output.extend_from_slice(piece);
        }
        Ok(())
    }

    /// Sends all that is queued, or fails once the client has taken too long over it.
    pub fn flush(&mut self) -> io::Result<()> {
        let end = Instant::now() + self.patience;
        while !self.push()? {
            if !self.wait(WRITABLE, end)? {
                return Err(timed_out("the client doesn't take its answer"));
            }
        }
        Ok(())
    }

    /// Reads and drops up to `most` bytes the client still sends, for `within` at most: whether all of them came. It
    /// starts with what is in [`Client::input`].
    pub fn discard(&mut self, mut most: u64, within: Duration) -> io::Result<bool> {
        let end = Instant::now() + within;
        loop {
            let count = most.min(self.input.len() as u64);
            self.input.drain(..count as usize);
            most -= count;
            if most == 0 {
                return Ok(true);
            }
            if self.fill(end)? != Got::Some {
                return Ok(false);
            }
        }
    }

    /// Ends the connection. A client that is still sending would get a reset, and could lose the answer it hasn't read
    /// yet, so what it sends is dropped for a moment first.
    pub fn close(mut self) {
        if let Some(tls) = &mut self.tls {
            tls.send_close_notify();
        }
        // The answer is out, or can't be: there is nobody left to tell of a failure here.
        if self.flush().is_ok() && self.socket.shutdown(Shutdown::Write).is_ok() {
            let _ = self.discard(1024 * 1024, Duration::from_secs(2));
        }
    }
}
