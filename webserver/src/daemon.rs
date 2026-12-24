//! The server's processes. The one the script starts returns to it as soon as the ports are listened on. It leaves two
//! behind, both named as it was, `lighttpd` on the BMC, for the script ends them by that name: a small one that only
//! waits, and the server, which the first starts again should it ever die.

use std::time::{Duration, Instant};

use crate::log;
use crate::sys::{self, Forked};

/// What the server's process does: it serves for as long as the function it is given says so.
pub type Serve<'a> = &'a dyn Fn(&dyn Fn() -> bool) -> Result<(), String>;

/// Goes into the background and serves there. Gives control back to the starting process alone, with nothing left to do
/// for it; must be called while this process has no other thread.
pub fn start(serve: Serve) -> Result<(), String> {
    match sys::fork().map_err(|error| format!("it can't go into the background: {error}"))? {
        Forked::Parent(_) => return Ok(()),
        Forked::Child => {}
    }
    if let Err(error) = sys::detach() {
        log::say(format_args!("it can't leave the script that started it: {error}"));
        std::process::exit(1);
    }
    keep(serve)
}

/// Keeps a server running, for good.
fn keep(serve: Serve) -> ! {
    let keeper = std::process::id();
    let mut pause = Duration::from_secs(1);
    loop {
        let begun = Instant::now();
        match sys::fork() {
            Ok(Forked::Child) => {
                let served = sys::die_with(keeper).map_err(|error| error.to_string()).and_then(|()| {
                    log::say(format_args!("process {} serves, kept by {keeper}", std::process::id()));
                    serve(&|| std::os::unix::process::parent_id() == keeper)
                });
                if let Err(error) = served {
                    log::say(format_args!("the server stops: {error}"));
                    std::process::exit(1);
                }
                std::process::exit(0);
            }
            Ok(Forked::Parent(pid)) => match sys::wait_for(pid) {
                Ok(how) => log::say(format_args!("the server, process {pid}, ended: {how}; it is started again")),
                Err(error) => log::say(format_args!("the server, process {pid}, can't be waited for: {error}")),
            },
            Err(error) => log::say(format_args!("the server can't be started: {error}")),
        }
        // Never at once: `killall -9 lighttpd` may have killed the server a moment before it kills this process. And ever
        // later for one that can't even start.
        let lasted = begun.elapsed() > Duration::from_secs(60);
        pause = if lasted { Duration::from_secs(1) } else { (pause * 2).min(Duration::from_secs(30)) };
        std::thread::sleep(pause);
    }
}
