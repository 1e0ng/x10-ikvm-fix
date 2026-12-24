//! The CGI programs: closed ones, each started for one request and ended with it.

use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::client::{Got, PIECE};
use crate::log;
use crate::program::{Call, Program};
use crate::sys;
use crate::unpoisoned;

/// So many programs may run at once, the rest wait: each takes one or two of the BMC's 79 MB, and it has one processor.
pub struct Gate {
    free: Mutex<usize>,
    freed: Condvar,
}

/// A place among the programs that run. Given back once the program is gone.
pub struct Pass(Arc<Gate>);

impl Gate {
    pub fn new(places: usize) -> Gate {
        Gate { free: Mutex::new(places), freed: Condvar::new() }
    }

    /// A place, once there is one, `within` at most.
    pub fn enter(self: &Arc<Self>, within: Duration) -> Option<Pass> {
        let waited = self.freed.wait_timeout_while(unpoisoned(&self.free), within, |free| *free == 0);
        let (mut free, _) = waited.unwrap_or_else(PoisonError::into_inner);
        *free = free.checked_sub(1)?;
        Some(Pass(self.clone()))
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        *unpoisoned(&self.0.free) += 1;
        self.0.freed.notify_one();
    }
}

/// A CGI program at work.
pub struct Cgi {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
    given: Vec<u8>,
    body_over: bool,
    /// Its output has ended.
    over: bool,
    pass: Pass,
}

impl Cgi {
    /// Starts the program of `call`, run by `handler` unless that is empty, in the program's folder and with nothing but
    /// lighttpd's variables.
    pub fn start(call: &Call, handler: &str, pass: Pass) -> io::Result<Cgi> {
        let script = Path::new(OsStr::from_bytes(&call.script_file));
        let mut command = Command::new(if handler.is_empty() { script } else { Path::new(handler) });
        if !handler.is_empty() {
            command.arg(script);
        }
        command.env_clear();
        let variables = call.cgi(|name| std::env::var_os(name));
        // Of two header fields that make the same variable the first counts, as getenv finds it in lighttpd's list.
        for (name, value) in variables.iter().rev() {
            command.env(OsStr::from_bytes(name), OsStr::from_bytes(value));
        }
        command.current_dir(script.parent().unwrap_or(Path::new("/")));
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        sys::prepare(&mut command, true);
        let mut child = command.spawn()?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("a program without its pipes"));
        };
        for fd in [input.as_raw_fd(), output.as_raw_fd()] {
            sys::never_wait(fd)?;
        }
        Ok(Cgi { child, input: Some(input), output, given: Vec::new(), body_over: false, over: false, pass })
    }

    /// The program's output is over: how it ended, if it does so within a moment, as nearly all do. A slower one goes on
    /// alone, watched by `leftovers`.
    pub fn ended(self, leftovers: &Leftovers, within: Duration) -> io::Result<Option<ExitStatus>> {
        let Cgi { mut child, output, over, pass, .. } = self;
        if !over {
            leftovers.hold(output);
        }
        let end = Instant::now() + within;
        loop {
            if let Some(status) = child.try_wait()? {
                if let Some(signal) = status.signal() {
                    log::say(format_args!("a CGI program was ended by signal {signal}"));
                }
                return Ok(Some(status));
            }
            if Instant::now() >= end {
                leftovers.watch(child, pass, false);
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops the program, whose client is gone or whose request can't be finished: SIGTERM, as lighttpd's.
    pub fn stop(self, leftovers: &Leftovers) {
        if let Err(error) = sys::signal(self.child.id(), libc::SIGTERM) {
            log::say(format_args!("a CGI program can't be stopped: {error}"));
        }
        leftovers.hold(self.output);
        leftovers.watch(self.child, self.pass, true);
    }
}

impl Program for Cgi {
    fn output(&self) -> RawFd {
        self.output.as_raw_fd()
    }

    fn waits(&self) -> Option<RawFd> {
        self.input.as_ref().filter(|_| !self.given.is_empty()).map(AsRawFd::as_raw_fd)
    }

    fn give(&mut self, body: &[u8]) {
        // One that has closed its input doesn't want the rest.
        if self.input.is_some() {
            self.given.extend_from_slice(body);
        }
    }

    fn end_of_body(&mut self) {
        self.body_over = true;
    }

    fn push(&mut self) -> io::Result<()> {
        while let Some(input) = self.input.as_mut().filter(|_| !self.given.is_empty()) {
            match input.write(&self.given) {
                Ok(count) => drop(self.given.drain(..count)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::BrokenPipe => {
                    self.given.clear();
                    self.input = None;
                }
                Err(error) => return Err(error),
            }
        }
        if self.body_over {
            self.input = None;
        }
        Ok(())
    }

    fn read(&mut self, printed: &mut Vec<u8>) -> io::Result<Got> {
        let had = printed.len();
        printed.resize(had + PIECE, 0);
        let result = loop {
            match self.output.read(&mut printed[had..]) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                result => break result,
            }
        };
        printed.truncate(had + result.as_ref().map_or(0, |count| *count));
        match result {
            Ok(0) => {
                self.over = true;
                Ok(Got::End)
            }
            Ok(_) => Ok(Got::Some),
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(Got::Nothing),
            Err(error) => Err(error),
        }
    }

    fn gone(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
}

/// How long a program may go on once its request is over, and once it was asked to end. Both are longer than the flash
/// of a firmware takes: a program that doesn't heed SIGTERM may have its reason.
const AFTER_ITS_REQUEST: Duration = Duration::from_secs(600);
const AFTER_SIGTERM: Duration = Duration::from_secs(900);
/// So many outputs are held open at once, the newest.
const HELD: usize = 16;

/// Programs whose request is over and that haven't ended yet, each keeping its place among the running ones until it
/// has; and the outputs of those that left a child behind.
#[derive(Default)]
pub struct Leftovers {
    programs: Mutex<Vec<Leftover>>,
    outputs: Mutex<Vec<ChildStdout>>,
}

struct Leftover {
    child: Child,
    pass: Pass,
    /// When it is to be asked to end with SIGTERM, or made to with SIGKILL.
    due: Instant,
    asked: bool,
}

impl Leftovers {
    fn watch(&self, child: Child, pass: Pass, asked: bool) {
        let due = Instant::now() + if asked { AFTER_SIGTERM } else { AFTER_ITS_REQUEST };
        unpoisoned(&self.programs).push(Leftover { child, pass, due, asked });
    }

    /// Goes on reading `output`, whose answer is over but which a program or its child still has. The update's program
    /// leaves the flash of the firmware to a child: if that prints a word to an output closed on it, the write fails, and
    /// what it makes of that in the middle of the flash nobody knows.
    fn hold(&self, output: ChildStdout) {
        let mut outputs = unpoisoned(&self.outputs);
        if outputs.len() >= HELD {
            outputs.remove(0);
        }
        outputs.push(output);
    }

    /// Lets go of those that have ended, and sees to those that are late. Called about every second.
    pub fn tend(&self) {
        unpoisoned(&self.outputs).retain_mut(|output| {
            let mut piece = [0; 4096];
            // A pipe's worth at most, so that one that prints without end doesn't keep the server.
            for _ in 0..16 {
                match output.read(&mut piece) {
                    Ok(0) => return false,
                    Ok(_) => {}
                    Err(error) => return matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
                }
            }
            true
        });
        unpoisoned(&self.programs).retain_mut(|leftover| {
            let gone = match leftover.child.try_wait() {
                Ok(status) => status.is_some(),
                Err(error) => {
                    log::say(format_args!("a CGI program can't be waited for: {error}"));
                    true
                }
            };
            if !gone && Instant::now() >= leftover.due {
                let signal = if leftover.asked { libc::SIGKILL } else { libc::SIGTERM };
                log::say(format_args!("a CGI program that doesn't end gets signal {signal}"));
                if let Err(error) = sys::signal(leftover.child.id(), signal) {
                    log::say(format_args!("it can't be stopped: {error}"));
                }
                (leftover.asked, leftover.due) = (true, Instant::now() + AFTER_SIGTERM);
            }
            // Its place goes back with it.
            let _ = &leftover.pass;
            !gone
        });
    }
}
