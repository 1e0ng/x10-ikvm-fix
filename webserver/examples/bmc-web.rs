//! `/usr/local/httpd/sbin/lighttpd` on the BMC, called as its `/etc/init.d/httpd` calls lighttpd:
//!
//! - `lighttpd -t -f CONFIG` says "Syntax OK" if CONFIG can be served, and what is wrong with it otherwise. The script
//!   looks for the OK alone.
//! - `lighttpd -f CONFIG -m lib/` listens, goes into the background and returns.
//! - `-D` stays in the foreground, as lighttpd's, for a trial.
//!
//! It is an example in name alone (Cargo.toml).

use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bmc_web::config::Site;
use bmc_web::options::options;
use bmc_web::server::{self, Limits, Server};
use bmc_web::{daemon, log, tls};

/// The firmware's own program for certificates: with `-newca` it makes a new key and certificate, /nv/server.pem.
const MAKER: &str = "/etc/ssl/CA.sh";

fn run() -> Result<(), String> {
    let options = options(std::env::args().skip(1))?;
    let site = Site::load(&options.config)?;
    if options.test {
        println!("Syntax OK");
        return Ok(());
    }
    log::to(&site.error_log).map_err(|error| format!("{}: {error}", site.error_log.display()))?;
    // Before going into the background, so that the script's output, the BMC's console, says what is wrong.
    let key = tls::load_or_make(&site.ports.pem, Command::new(MAKER).arg("-newca"))?;
    let listeners = server::listeners(&site)?;
    std::panic::set_hook(Box::new(|panic| log::say(format_args!("a fault of this server's own: {panic}"))));
    let serve = |wanted: &dyn Fn() -> bool| {
        let begun = Instant::now();
        let tls = tls::config(key.clone())?;
        if begun.elapsed() > Duration::from_secs(1) {
            log::say(format_args!("the kernel's random numbers came after {} s", begun.elapsed().as_secs()));
        }
        let server = Server::new(site.clone(), tls, Limits::default());
        Arc::new(server).run(&listeners, wanted);
        Ok(())
    };
    if options.foreground { serve(&|| true) } else { daemon::start(&serve) }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The script takes any OK for a sound configuration, so an error never has one.
            eprintln!("{}", error.replace("OK", "ok"));
            ExitCode::FAILURE
        }
    }
}
