//! The web server for a Supermicro X10 board's BMC with ATEN's firmware 3.90, in place of its lighttpd 1.4.32 (README.md).

pub mod cgi;
pub mod client;
pub mod config;
pub mod daemon;
pub mod fastcgi;
pub mod files;
pub mod log;
pub mod options;
pub mod ports;
pub mod program;
pub mod request;
pub mod response;
pub mod server;
pub mod sys;
pub mod text;
pub mod tls;
pub mod uri;
pub mod websocket;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// `mutex`, locked. A connection that panicked while it held one has left nothing half done in it: each is held for a
/// few plain steps, and the others go on.
pub(crate) fn unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
