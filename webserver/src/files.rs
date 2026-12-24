//! The files under the document root: what an address names there, and a file sent, whole, in part, or not at all because
//! the client has it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;

use ring::digest;

use crate::client::{Client, PIECE};
use crate::config::Site;
use crate::request::Request;
use crate::response::{self, Headers};
use crate::text::{from_http_date, http_date};
use crate::unpoisoned;

/// What an address names, as lighttpd's http_response_prepare and mod_indexfile find it.
#[derive(Debug)]
pub enum Found {
    /// A file, the path it was found by, and what follows it in that path. Not `regular`: a socket or a device.
    File { file: Vec<u8>, name: Vec<u8>, rest: Vec<u8>, regular: bool },
    /// A folder asked for without its last slash.
    Folder,
    /// An error's status.
    Not(u16),
}

fn about(path: &[u8]) -> io::Result<Metadata> {
    std::fs::metadata(Path::new(OsStr::from_bytes(path)))
}

pub fn find(site: &Site, path: &[u8]) -> Found {
    let full = |name: &[u8]| [site.root.as_bytes(), name.strip_prefix(b"/").unwrap_or(name)].concat();
    let file = full(path);
    match about(&file) {
        Ok(found) if found.is_dir() && path.last() != Some(&b'/') => Found::Folder,
        Ok(found) if found.is_dir() => {
            // The first index file that is there.
            for index in &site.index_files {
                let name = [path, index.as_bytes()].concat();
                if let Ok(about) = about(&full(&name)) {
                    return Found::File { file: full(&name), name, rest: Vec::new(), regular: about.is_file() };
                }
            }
            Found::Not(404)
        }
        Ok(about) => Found::File { file, name: path.to_vec(), rest: Vec::new(), regular: about.is_file() },
        Err(error) => match error.raw_os_error() {
            // A file is in the path before its end: the program it may be gets the rest as PATH_INFO.
            Some(libc::ENOTDIR) => {
                let mut end = path.len();
                while let Some(slash) = path[..end].iter().rposition(|byte| *byte == b'/').filter(|slash| *slash > 0) {
                    end = slash;
                    if let Ok(about) = about(&full(&path[..end])) {
                        if !about.is_file() {
                            break;
                        }
                        let (name, rest) = (path[..end].to_vec(), path[end..].to_vec());
                        return Found::File { file: full(&name), name, rest, regular: true };
                    }
                }
                Found::Not(404)
            }
            Some(libc::EACCES) => Found::Not(403),
            _ => Found::Not(404),
        },
    }
}

/// The ETag of each file sent so far. The BMC's web filesystem has no times, every file is of 1 January 1970, so an ETag
/// of lighttpd's, made of the file's number, size and time, may stay the same when a firmware's update changes the file.
/// These are of the content, which is read once for it, the first time.
#[derive(Default)]
pub struct Etags(Mutex<BTreeMap<Vec<u8>, (Stamp, String)>>);

/// What changes when a file that can change does: its device, its number, its size, its times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp(u64, u64, u64, [i64; 4]);

/// More than the web filesystem has files: a client can only have a file that is there remembered.
const REMEMBERED: usize = 1024;

impl Etags {
    fn of(&self, path: &[u8], file: &mut File, about: &Metadata) -> io::Result<String> {
        let times = [about.mtime(), about.mtime_nsec(), about.ctime(), about.ctime_nsec()];
        let stamp = Stamp(about.dev(), about.ino(), about.size(), times);
        if let Some((_, etag)) = unpoisoned(&self.0).get(path).filter(|(had, _)| *had == stamp) {
            return Ok(etag.clone());
        }
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut piece = vec![0; PIECE];
        loop {
            match file.read(&mut piece)? {
                0 => break,
                count => hash.update(&piece[..count]),
            }
        }
        file.seek(SeekFrom::Start(0))?;
        let hash = hash.finish();
        let etag = format!("\"{}\"", hash.as_ref()[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>());
        let mut known = unpoisoned(&self.0);
        if known.len() >= REMEMBERED {
            known.clear();
        }
        known.insert(path.to_vec(), (stamp, etag.clone()));
        Ok(etag)
    }
}

/// Which bytes of a file are asked for: from the first of each pair to the second.
#[derive(Debug, PartialEq, Eq)]
enum Ranges {
    Whole,
    Parts(Vec<(u64, u64)>),
    Beyond,
}

/// The parts `range`, a Range header, asks of `size` bytes, as mod_staticfile's http_response_parse_range reads it. One
/// that makes no sense is no range, as HTTP has it, where lighttpd sends an empty answer.
fn ranges(range: &[u8], size: u64) -> Ranges {
    let Some(list) = std::str::from_utf8(range).ok().and_then(|text| {
        let (unit, list) = text.split_once('=')?;
        unit.eq_ignore_ascii_case("bytes").then_some(list)
    }) else {
        return Ranges::Whole;
    };
    let mut parts = Vec::new();
    for part in list.split(',') {
        let Some((first, last)) = part.trim().split_once('-') else { return Ranges::Whole };
        let part = match (first.parse::<u64>(), last.parse::<u64>()) {
            (Err(_), Ok(count)) if first.is_empty() => {
                if count == 0 {
                    return Ranges::Beyond;
                }
                (size.saturating_sub(count), size.saturating_sub(1))
            }
            (Ok(first), Err(_)) if last.is_empty() => (first, size.saturating_sub(1)),
            (Ok(first), Ok(last)) if first <= last => (first, last.min(size.saturating_sub(1))),
            _ => return Ranges::Whole,
        };
        if part.0 >= size {
            return Ranges::Beyond;
        }
        parts.push(part);
    }
    // Nobody who means well asks for more parts than this at once.
    if parts.len() > 8 { Ranges::Whole } else { Ranges::Parts(parts) }
}

/// Whether `etag` is among those of `list`, an If-None-Match.
fn listed(list: &[u8], etag: &str) -> bool {
    let bare = |tag: &[u8]| tag.trim_ascii().strip_prefix(b"W/").unwrap_or(tag.trim_ascii()).to_vec();
    list.split(|byte| *byte == b',').map(bare).any(|tag| tag == etag.as_bytes())
}

const BOUNDARY: &str = "fkj49sn38dcn3";

/// How a file is answered.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    NotModified,
    /// The client's condition isn't met.
    Failed,
    Send(Ranges),
}

fn plan(request: &Request, etag: &str, modified: i64, size: u64) -> Plan {
    // A file of the web filesystem says nothing by its time, which is always 0.
    let modified = (modified != 0).then_some(modified);
    if let Some(list) = request.field("If-None-Match") {
        if listed(list, etag) {
            return if matches!(request.method, "GET" | "HEAD") { Plan::NotModified } else { Plan::Failed };
        }
    } else if let (Some(since), Some(modified)) = (request.field("If-Modified-Since"), modified) {
        let since = std::str::from_utf8(since).ok().and_then(|text| from_http_date(text.split(';').next()?.trim()));
        if since.is_some_and(|since| modified <= since) {
            return Plan::NotModified;
        }
    }
    let same = match request.field("If-Range") {
        Some(tag) if tag.starts_with(b"\"") => tag == etag.as_bytes(),
        Some(date) => modified.is_some_and(|modified| date == http_date(modified).as_bytes()),
        None => true,
    };
    match request.field("Range").filter(|_| same) {
        Some(range) => Plan::Send(ranges(range, size)),
        None => Plan::Send(Ranges::Whole),
    }
}

impl Etags {
    /// Sends the file `path` to the client, as mod_staticfile does, `headers` being the configuration's.
    pub fn send(
        &self,
        client: &mut Client,
        request: &Request,
        kind: &str,
        path: &[u8],
        mut headers: Headers,
    ) -> io::Result<()> {
        let mut file = File::open(Path::new(OsStr::from_bytes(path)))?;
        let about = file.metadata()?;
        let etag = self.of(path, &mut file, &about)?;
        headers.set("Content-Type", kind);
        headers.set("Accept-Ranges", "bytes");
        headers.set("ETag", &etag);
        // Without a time a browser asks again with the ETag. With lighttpd's, 1 January 1970, it holds a file for good
        // for years, a tenth of its age, whatever a firmware's update did to it since.
        if about.mtime() != 0 {
            headers.set("Last-Modified", &http_date(about.mtime()));
        }
        let size = about.size();
        let (status, parts) = match plan(request, &etag, about.mtime(), size) {
            Plan::NotModified => (304, None),
            Plan::Failed => return error(client, request, 412, headers),
            Plan::Send(Ranges::Beyond) => return error(client, request, 416, headers),
            Plan::Send(Ranges::Whole) => (200, Some(vec![(String::new(), 0, size)])),
            Plan::Send(Ranges::Parts(parts)) => (206, Some(framed(&parts, size, kind, &mut headers))),
        };
        if let Some(parts) = &parts {
            let length: u64 = parts.iter().map(|(before, _, count)| before.len() as u64 + count).sum();
            headers.set("Content-Length", &length.to_string());
        }
        client.queue(&response::head(request.http11, status, headers, request.keep_alive))?;
        if request.method != "HEAD" {
            let mut piece = vec![0; PIECE];
            for (before, from, count) in parts.iter().flatten() {
                client.queue(before.as_bytes())?;
                file.seek(SeekFrom::Start(*from))?;
                let mut left = *count;
                while left > 0 {
                    let want = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    // A file that got shorter meanwhile breaks the connection: its length has been said.
                    file.read_exact(&mut piece[..want])?;
                    client.queue(&piece[..want])?;
                    left -= want as u64;
                }
            }
        }
        client.flush()
    }
}

/// What is sent for `parts` of a file of `size` bytes: before each a text, then from where how many bytes. One part is
/// sent bare, several as lighttpd frames them.
fn framed(parts: &[(u64, u64)], size: u64, kind: &str, headers: &mut Headers) -> Vec<(String, u64, u64)> {
    if let [(first, last)] = parts {
        headers.set("Content-Range", &format!("bytes {first}-{last}/{size}"));
        return vec![(String::new(), *first, last - first + 1)];
    }
    headers.set("Content-Type", &format!("multipart/byteranges; boundary={BOUNDARY}"));
    let part = |(first, last): &(u64, u64)| {
        let before =
            format!("\r\n--{BOUNDARY}\r\nContent-Range: bytes {first}-{last}/{size}\r\nContent-Type: {kind}\r\n\r\n");
        (before, *first, last - first + 1)
    };
    parts.iter().map(part).chain([(format!("\r\n--{BOUNDARY}--\r\n"), 0, 0)]).collect()
}

/// Sends lighttpd's page for the error `status`.
pub fn error(client: &mut Client, request: &Request, status: u16, mut headers: Headers) -> io::Result<()> {
    let page = response::error_page(status);
    headers.set("Content-Type", "text/html");
    headers.set("Content-Length", &page.len().to_string());
    client.queue(&response::head(request.http11, status, headers, request.keep_alive))?;
    if request.method != "HEAD" {
        client.queue(page.as_bytes())?;
    }
    client.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_read_as_lighttpd_reads_it() {
        let read = |text: &str| ranges(text.as_bytes(), 100);
        assert_eq!(read("bytes=0-9"), Ranges::Parts(vec![(0, 9)]));
        assert_eq!(read("bytes=90-"), Ranges::Parts(vec![(90, 99)]));
        assert_eq!(read("bytes=-5"), Ranges::Parts(vec![(95, 99)]));
        assert_eq!(read("bytes=-500"), Ranges::Parts(vec![(0, 99)]));
        assert_eq!(read("bytes=50-500"), Ranges::Parts(vec![(50, 99)]));
        assert_eq!(read("bytes=0-0, 5-6"), Ranges::Parts(vec![(0, 0), (5, 6)]));
        for beyond in ["bytes=100-", "bytes=-0", "bytes=0-1,200-300"] {
            assert_eq!(read(beyond), Ranges::Beyond, "{beyond}");
        }
        for whole in
            ["bytes=9-3", "bytes=a-b", "bytes", "items=0-5", "bytes=1-2-3", "bytes=0-1,1-2,2-3,3-4,4-5,5-6,6-7,7-8,8-9"]
        {
            assert_eq!(read(whole), Ranges::Whole, "{whole}");
        }
        assert_eq!(ranges(b"bytes=0-", 0), Ranges::Beyond);
    }

    #[test]
    fn a_client_that_has_the_file_isn_t_sent_it() {
        let plan_of = |method: &str, fields: &str, modified: i64| {
            let head = format!("{method} / HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n{fields}\r\n\r\n");
            plan(&Request::parse(head.as_bytes()).unwrap(), "\"abc\"", modified, 10)
        };
        assert_eq!(plan_of("GET", "If-None-Match: \"abc\"", 0), Plan::NotModified);
        assert_eq!(plan_of("HEAD", "If-None-Match: \"x\", W/\"abc\"", 0), Plan::NotModified);
        assert_eq!(plan_of("POST", "If-None-Match: \"abc\"", 0), Plan::Failed);
        assert_eq!(plan_of("GET", "If-None-Match: \"x\"", 0), Plan::Send(Ranges::Whole));
        // The web filesystem's 1 January 1970 is no time a file was changed at.
        let since = "If-Modified-Since: Thu, 01 Jan 1970 00:00:00 GMT";
        assert_eq!(plan_of("GET", since, 0), Plan::Send(Ranges::Whole));
        assert_eq!(plan_of("GET", since, 5), Plan::Send(Ranges::Whole));
        assert_eq!(plan_of("GET", "If-Modified-Since: Thu, 01 Jan 1970 00:00:05 GMT", 5), Plan::NotModified);
        assert_eq!(plan_of("GET", "Range: bytes=1-2\r\nIf-Range: \"abc\"", 0), Plan::Send(Ranges::Parts(vec![(1, 2)])));
        assert_eq!(plan_of("GET", "Range: bytes=1-2\r\nIf-Range: \"x\"", 0), Plan::Send(Ranges::Whole));
        assert_eq!(
            plan_of("GET", "Range: bytes=1-2\r\nIf-Range: Thu, 01 Jan 1970 00:00:00 GMT", 0),
            Plan::Send(Ranges::Whole)
        );
    }
}
