//! `/usr/local/httpd/sbin/lighttpd` of 3.90, lighttpd 1.4.32 of 2012, replaced whole by our own web server
//! ([webserver/](../webserver), whose README says how it differs). It keeps the name, by which the firmware's
//! /etc/init.d/httpd starts it and ends it.

use anyhow::Result;

/// Our server built for the BMC, as webserver/ keeps it; its tests/stage.rs says whether its sources are still those.
pub const SERVER: &[u8] = include_bytes!("../webserver/firmware/lighttpd");

/// Our server, in place of the file given, which patch.rs has proven 3.90's lighttpd.
pub fn ours(_: &[u8]) -> Result<Vec<u8>> {
    Ok(SERVER.to_vec())
}
