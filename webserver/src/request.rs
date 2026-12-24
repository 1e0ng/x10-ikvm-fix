//! A request's head, read as strictly as lighttpd's http_request_parse reads one, which answers the same faults with the
//! same statuses. Two things are stricter: a head folded over lines is refused, and so is any body sent in chunks, not
//! only a POST's, whose chunks lighttpd would take for the next request.

use crate::text::{find, leading_number};
use crate::uri;

/// The methods this server knows. lighttpd knows WebDAV's too and refuses them later: both ways it is a 501.
const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
/// More header fields than any browser sends.
const FIELDS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    /// HTTP/1.1, and not 1.0.
    pub http11: bool,
    /// The address as the client sent it, without a scheme and a host it may have had.
    pub uri: Vec<u8>,
    /// The Host header, sound, or the host of the address; empty for a request of HTTP/1.0 that has none.
    pub host: Vec<u8>,
    /// In the order they came, those with the same name put together with commas.
    pub fields: Vec<(Vec<u8>, Vec<u8>)>,
    /// Its body's size.
    pub length: u64,
    pub keep_alive: bool,
}

/// A request that isn't answered but refused, and by which HTTP version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub http11: bool,
}

/// The lines of `text`, which only `\r\n` ends. Nothing for one with a `\r` or a `\n` of its own: what stands between this
/// server and its client may take it for two lines, and the two would see different requests.
fn lines(text: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let (mut lines, mut rest) = (Vec::new(), text);
    while let Some(at) = find(rest, b"\r\n") {
        lines.push(&rest[..at]);
        rest = &rest[at + 2..];
    }
    lines.push(rest);
    let whole = |line: &&[u8]| !line.iter().any(|byte| matches!(byte, b'\r' | b'\n'));
    lines.iter().all(whole).then(|| lines.into_iter())
}

impl Request {
    /// The value of the header field `name`.
    pub fn field(&self, name: &str) -> Option<&[u8]> {
        self.fields.iter().find(|(key, _)| key.eq_ignore_ascii_case(name.as_bytes())).map(|(_, value)| value.as_slice())
    }

    /// Whether the header field `name` lists `word`.
    pub fn lists(&self, name: &str, word: &str) -> bool {
        self.field(name).is_some_and(|value| {
            value.split(|byte| *byte == b',').any(|part| part.trim_ascii().eq_ignore_ascii_case(word.as_bytes()))
        })
    }

    /// `head`, all of a request before its body, its last empty line included.
    pub fn parse(head: &[u8]) -> Result<Request, Refusal> {
        let refuse = |status, http11| Err(Refusal { status, http11 });
        let Some(mut lines) = lines(head.strip_suffix(b"\r\n\r\n").unwrap_or(head)) else { return refuse(400, false) };
        let first = lines.next().unwrap_or_default();
        let words: Vec<&[u8]> = first.split(|byte| *byte == b' ').collect();
        let [method, target, version] = words[..] else { return refuse(400, false) };
        let Some(method) = METHODS.iter().find(|known| known.as_bytes() == method) else { return refuse(501, false) };
        let http11 = match version.strip_prefix(b"HTTP/").and_then(|version| {
            let dot = version.iter().position(|byte| *byte == b'.')?;
            let number =
                |digits: &[u8]| digits.iter().all(u8::is_ascii_digit).then(|| leading_number(digits)).flatten();
            Some((number(&version[..dot])?, number(&version[dot + 1..])?))
        }) {
            Some((1, 1)) => true,
            Some((1, 0)) => false,
            Some(_) => return refuse(505, false),
            None => return refuse(400, false),
        };
        // `GET https://host/path`, as a proxy is asked.
        let rest = target.strip_prefix(b"http://").or_else(|| target.strip_prefix(b"https://"));
        let (named, uri) = match rest.and_then(|rest| Some((rest, rest.iter().position(|byte| *byte == b'/')?))) {
            Some((rest, slash)) => (Some(&rest[..slash]), &rest[slash..]),
            None => (None, target),
        };
        if uri.is_empty() || uri.iter().any(|byte| *byte <= 32 || *byte == 127 || *byte == 255) {
            return refuse(400, http11);
        }
        let mut request = Request {
            method,
            http11,
            uri: uri.to_vec(),
            host: Vec::new(),
            fields: Vec::new(),
            length: 0,
            keep_alive: http11,
        };
        if let Some(host) = named {
            request.fields.push((b"Host".to_vec(), host.to_vec()));
        }
        let bad = Refusal { status: 400, http11 };
        let mut count = 0;
        for line in lines {
            count += 1;
            if count > FIELDS {
                return Err(bad);
            }
            let (name, value) = field(line).ok_or(bad)?;
            if value.is_empty() || named.is_some() && name.eq_ignore_ascii_case(b"Host") {
                continue;
            }
            request.add(name, value).map_err(|()| bad)?;
        }
        request.finished()
    }

    /// Adds a header field: an error for a second one of those there can be only one of.
    fn add(&mut self, name: &[u8], value: &[u8]) -> Result<(), ()> {
        let Some((_, had)) = self.fields.iter_mut().find(|(key, _)| key.eq_ignore_ascii_case(name)) else {
            self.fields.push((name.to_vec(), value.to_vec()));
            return Ok(());
        };
        for single in ["Content-Length", "Content-Type", "Host", "Range"] {
            if name.eq_ignore_ascii_case(single.as_bytes()) {
                return Err(());
            }
        }
        // The first ETag is the one that counts, and a proxy may send If-Modified-Since twice, but the same.
        if name.eq_ignore_ascii_case(b"If-None-Match")
            || name.eq_ignore_ascii_case(b"If-Modified-Since") && had == value
        {
            return Ok(());
        }
        if name.eq_ignore_ascii_case(b"If-Modified-Since") {
            return Err(());
        }
        had.extend_from_slice(b", ");
        had.extend_from_slice(value);
        Ok(())
    }

    /// What the fields say about the whole: the host, the connection, the body.
    fn finished(mut self) -> Result<Request, Refusal> {
        let http11 = self.http11;
        let refuse = |status| Err(Refusal { status, http11 });
        for word in self.field("Connection").unwrap_or_default().split(|byte| *byte == b',') {
            // The first of the two words that is there counts.
            if word.trim_ascii().eq_ignore_ascii_case(b"keep-alive") {
                self.keep_alive = true;
                break;
            }
            if word.trim_ascii().eq_ignore_ascii_case(b"close") {
                self.keep_alive = false;
                break;
            }
        }
        match self.field("Host").map(uri::host) {
            Some(Some(host)) => self.host = host,
            None if !http11 => {}
            _ => return refuse(400),
        }
        if self.field("Transfer-Encoding").is_some() {
            return refuse(411);
        }
        let length = match self.field("Content-Length") {
            Some(digits) if digits.iter().all(u8::is_ascii_digit) => match leading_number(digits) {
                Some(length) if length <= i32::MAX as u64 => Some(length),
                _ => return refuse(413),
            },
            Some(_) => return refuse(400),
            None => None,
        };
        match (self.method, length) {
            ("GET" | "HEAD", Some(1..)) => return refuse(400),
            ("POST", None) => return refuse(411),
            _ => {}
        }
        self.length = length.unwrap_or(0);
        Ok(self)
    }
}

/// A line of the head as its name and its value, without the blanks around either.
fn field(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    let (name, value) = (line[..colon].trim_ascii_end(), line[colon + 1..].trim_ascii());
    let in_name = |byte: &u8| *byte > 32 && *byte != 127 && !b"()<>@,;:\\\"/[]?={}".contains(byte);
    let sound = !name.is_empty() && name.iter().all(in_name) && value.iter().all(|byte| *byte >= 32 || *byte == b'\t');
    sound.then_some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(head: &str) -> Result<Request, u16> {
        Request::parse(head.replace('\n', "\r\n").as_bytes()).map_err(|refusal| refusal.status)
    }

    #[test]
    fn a_browser_s_request_is_read() {
        let request = parsed(
            "POST /cgi/op.cgi?a=1 HTTP/1.1\nHost: ipmi.example:8443\nCookie: SID=x\nContent-Length: 12\ncookie:  y=z \nEmpty:\n\n",
        )
        .unwrap();
        assert_eq!((request.method, request.http11, request.keep_alive, request.length), ("POST", true, true, 12));
        assert_eq!(request.uri, b"/cgi/op.cgi?a=1");
        assert_eq!(request.host, b"ipmi.example:8443");
        assert_eq!(request.field("COOKIE"), Some(&b"SID=x, y=z"[..]));
        assert_eq!(request.field("Empty"), None);
        assert!(!parsed("GET / HTTP/1.1\nHost: a\nConnection: foo, Close\n\n").unwrap().keep_alive);
        assert!(!parsed("GET / HTTP/1.0\n\n").unwrap().keep_alive);
        assert!(parsed("GET / HTTP/1.0\nConnection: Keep-Alive\n\n").unwrap().keep_alive);
        let proxied = parsed("GET https://a.example/x HTTP/1.1\nHost: other\n\n").unwrap();
        assert_eq!((proxied.uri.as_slice(), proxied.host.as_slice()), (&b"/x"[..], &b"a.example"[..]));
    }

    #[test]
    fn only_a_whole_line_end_ends_a_line() {
        for head in [
            "GET / HTTP/1.1\nHost: a\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\nB: c\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\rB: c\r\n\r\n",
        ] {
            assert_eq!(Request::parse(head.as_bytes()), Err(Refusal { status: 400, http11: false }), "{head:?}");
        }
    }

    #[test]
    fn a_fault_gets_lighttpd_s_status() {
        for (head, status) in [
            ("GET /\n\n", 400),
            ("GET / HTTP/1.1 x\nHost: a\n\n", 400),
            ("\nGET / HTTP/1.1\nHost: a\n\n", 400),
            ("BREW / HTTP/1.1\nHost: a\n\n", 501),
            ("get / HTTP/1.1\nHost: a\n\n", 501),
            ("GET / HTTP/2.0\nHost: a\n\n", 505),
            ("GET / HTTP/x\nHost: a\n\n", 400),
            ("GET / FTP/1.1\nHost: a\n\n", 400),
            ("GET  HTTP/1.1\nHost: a\n\n", 400),
            ("GET /\u{1} HTTP/1.1\nHost: a\n\n", 400),
            ("GET / HTTP/1.1\n\n", 400),
            ("GET / HTTP/1.1\nHost: a b\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nHost: a\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nno colon\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nA(b): c\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nA: b\u{0}c\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nA: b\n  folded\n\n", 400),
            ("GET / HTTP/1.1\nHost: a\nContent-Length: 1\n\n", 400),
            ("POST / HTTP/1.1\nHost: a\n\n", 411),
            ("POST / HTTP/1.1\nHost: a\nTransfer-Encoding: chunked\n\n", 411),
            ("PUT / HTTP/1.1\nHost: a\nTransfer-Encoding: chunked\n\n", 411),
            ("POST / HTTP/1.1\nHost: a\nContent-Length: 1\nContent-Length: 1\n\n", 400),
            ("POST / HTTP/1.1\nHost: a\nContent-Length: +1\n\n", 400),
            ("POST / HTTP/1.1\nHost: a\nContent-Length: 99999999999\n\n", 413),
            ("POST / HTTP/1.1\nHost: a\nContent-Length: 99999999999999999999999\n\n", 413),
        ] {
            assert_eq!(parsed(head).map(|request| request.length), Err(status), "{head:?}");
        }
        let many = format!("GET / HTTP/1.1\nHost: a\n{}\n", "A: b\n".repeat(200));
        assert_eq!(parsed(&many), Err(400));
    }
}
