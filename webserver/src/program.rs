//! What the firmware's CGI programs and its FastCGI program have in common: the variables each gets, exactly
//! lighttpd's, how the beginning of what they print is read, and the two-way traffic while one runs: the request's body
//! goes to it as it comes and its answer to the client as it prints it, neither ever kept whole anywhere.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

use crate::client::{Client, Got, PIECE};
use crate::log;
use crate::request::Request;
use crate::response::{self, Headers};
use crate::sys::{self, Interest, READABLE, WRITABLE};
use crate::text::{find, leading_number};
use crate::uri::without_port;

/// What a program may print before its header is over.
const HEAD: usize = 64 * 1024;
/// How long a program that has ended may leave its output open: a child it left behind holds it, and prints nothing.
const LEFT_OPEN: Duration = Duration::from_secs(5);
/// The least a client has to send of a body, in bytes a second, once it has had a minute.
const LEAST_RATE: u64 = 64;

/// A request as a program is told of it.
pub struct Call<'a> {
    pub request: &'a Request,
    /// The address after the configuration's rewrite.
    pub uri: &'a [u8],
    pub query: Option<&'a [u8]>,
    /// The path up to the program, and what follows it.
    pub script_name: Vec<u8>,
    pub path_info: Vec<u8>,
    pub script_file: Vec<u8>,
    /// The document root, with its last slash.
    pub root: &'a str,
    pub client: SocketAddr,
    /// The address this server listens on, all zeros for any, and the one this connection came to.
    pub listening: SocketAddr,
    pub local: SocketAddr,
}

pub type Variables = Vec<(Vec<u8>, Vec<u8>)>;

/// A header field's variable: `Content-Type` as CONTENT_TYPE, any other `X-A` as HTTP_X_A.
fn variable(name: &[u8]) -> Vec<u8> {
    let prefix: &[u8] = if name.eq_ignore_ascii_case(b"Content-Type") { b"" } else { b"HTTP_" };
    let letter = |byte: &u8| if byte.is_ascii_alphanumeric() { byte.to_ascii_uppercase() } else { b'_' };
    prefix.iter().copied().chain(name.iter().map(letter)).collect()
}

impl Call<'_> {
    fn server_name(&self) -> Vec<u8> {
        if self.request.host.is_empty() {
            return self.listening.ip().to_string().into_bytes();
        }
        without_port(&self.request.host).to_ascii_lowercase()
    }

    fn protocol(&self) -> &'static str {
        if self.request.http11 { "HTTP/1.1" } else { "HTTP/1.0" }
    }

    fn finished(&self, list: &[(&str, &[u8])]) -> Variables {
        let own = list.iter().map(|(name, value)| (name.as_bytes().to_vec(), value.to_vec()));
        own.chain(self.request.fields.iter().map(|(name, value)| (variable(name), value.clone()))).collect()
    }

    /// The whole environment of a CGI program, as mod_cgi's cgi_create_env makes it, in its order: SERVER_ADDR is the
    /// address listened on, and there is no PATH. `own` gives this process's own variables: where the loader finds the
    /// libraries is the one thing a program inherits.
    pub fn cgi(&self, own: impl Fn(&str) -> Option<OsString>) -> Variables {
        let (server, port) = (self.listening.ip().to_string(), self.listening.port().to_string());
        let (client, client_port) = (self.client.ip().to_string(), self.client.port().to_string());
        let (name, length) = (self.server_name(), self.request.length.to_string());
        let mut list: Vec<(&str, &[u8])> = vec![
            // The configuration's server.tag, which is empty.
            ("SERVER_SOFTWARE", b""),
            ("SERVER_NAME", &name),
            ("GATEWAY_INTERFACE", b"CGI/1.1"),
            ("SERVER_PROTOCOL", self.protocol().as_bytes()),
            ("SERVER_PORT", port.as_bytes()),
            ("SERVER_ADDR", server.as_bytes()),
            ("REQUEST_METHOD", self.request.method.as_bytes()),
        ];
        if !self.path_info.is_empty() {
            list.push(("PATH_INFO", &self.path_info));
        }
        list.push(("REDIRECT_STATUS", b"200"));
        if let Some(query) = self.query {
            list.push(("QUERY_STRING", query));
        }
        list.extend([
            ("REQUEST_URI", self.request.uri.as_slice()),
            ("REMOTE_ADDR", client.as_bytes()),
            ("REMOTE_PORT", client_port.as_bytes()),
            ("HTTPS", b"on"),
            ("CONTENT_LENGTH", length.as_bytes()),
            ("SCRIPT_FILENAME", &self.script_file),
            ("SCRIPT_NAME", &self.script_name),
            ("DOCUMENT_ROOT", self.root.as_bytes()),
        ]);
        let loader = ["LD_PRELOAD", "LD_LIBRARY_PATH"].map(|name| (name, own(name)));
        list.extend(loader.iter().filter_map(|(name, value)| Some((*name, value.as_ref()?.as_bytes()))));
        self.finished(&list)
    }

    /// The parameters of a FastCGI request, as mod_fastcgi's fcgi_create_env makes them, in its order: SERVER_ADDR is the
    /// address the connection came to, and PATH_INFO and QUERY_STRING are there though empty.
    pub fn fastcgi(&self) -> Variables {
        let (server, port) = (self.local.ip().to_string(), self.listening.port().to_string());
        let (client, client_port) = (self.client.ip().to_string(), self.client.port().to_string());
        let (name, length) = (self.server_name(), self.request.length.to_string());
        let translated = [self.root.as_bytes(), &self.path_info].concat();
        let mut list: Vec<(&str, &[u8])> = vec![
            ("SERVER_SOFTWARE", b""),
            ("SERVER_NAME", &name),
            ("GATEWAY_INTERFACE", b"CGI/1.1"),
            ("SERVER_PORT", port.as_bytes()),
            ("SERVER_ADDR", server.as_bytes()),
            ("REMOTE_PORT", client_port.as_bytes()),
            ("REMOTE_ADDR", client.as_bytes()),
        ];
        if self.request.length > 0 {
            list.push(("CONTENT_LENGTH", length.as_bytes()));
        }
        list.extend([("SCRIPT_NAME", self.script_name.as_slice()), ("PATH_INFO", &self.path_info)]);
        if !self.path_info.is_empty() {
            list.push(("PATH_TRANSLATED", &translated));
        }
        list.extend([
            ("SCRIPT_FILENAME", self.script_file.as_slice()),
            ("DOCUMENT_ROOT", self.root.as_bytes()),
            ("REQUEST_URI", &self.request.uri),
        ]);
        if self.uri != self.request.uri {
            list.push(("REDIRECT_URI", self.uri));
        }
        list.extend([
            ("QUERY_STRING", self.query.unwrap_or_default()),
            ("REQUEST_METHOD", self.request.method.as_bytes()),
            ("REDIRECT_STATUS", b"200"),
            ("SERVER_PROTOCOL", self.protocol().as_bytes()),
            ("HTTPS", b"on"),
        ]);
        self.finished(&list)
    }
}

/// Whose rules a program's header is read by: mod_cgi's or mod_fastcgi's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Cgi,
    FastCgi,
}

#[derive(Debug, PartialEq, Eq)]
enum End {
    NotYet,
    /// It prints no header, and all of it is the answer's body.
    NoHeader,
    /// The header's lines end before the first number, and the body begins at the second.
    At(usize, usize),
}

/// Where the header ends in `output`. A CGI program's first line without a colon says that there is none.
fn end_of_head(kind: Kind, output: &[u8]) -> End {
    if kind == Kind::FastCgi {
        return match (find(output, b"\r\n\r\n"), find(output, b"\n\n")) {
            (Some(at), _) => End::At(at + 2, at + 4),
            (None, Some(at)) => End::At(at + 1, at + 2),
            (None, None) => End::NotYet,
        };
    }
    let mut header = output.starts_with(b"HTTP/1.");
    let mut last_line = 0;
    for (at, byte) in output.iter().enumerate() {
        match byte {
            b':' => header = true,
            b'\n' if !header => return End::NoHeader,
            b'\n' => {
                if last_line > 0 && (at - last_line == 1 || at - last_line == 2 && output[at - 1] == b'\r') {
                    return End::At(last_line + 1, at + 1);
                }
                last_line = at;
            }
            _ => {}
        }
    }
    End::NotYet
}

/// What a program's header says of the answer besides the fields it hands on.
#[derive(Debug, Default, PartialEq, Eq)]
struct Head {
    fields: Vec<(Vec<u8>, Vec<u8>)>,
    status: Option<u16>,
    length: Option<u64>,
    /// It wants the connection closed.
    closes: bool,
}

fn read_head(kind: Kind, text: &[u8]) -> Result<Head, String> {
    let mut head = Head::default();
    let mut moved = false;
    let status_of = |text: &[u8]| {
        let status = leading_number(text).and_then(|status| u16::try_from(status).ok());
        status
            .filter(|status| (200..1000).contains(status))
            .ok_or_else(|| format!("a status {:?}", text.escape_ascii().to_string()))
    };
    for (index, line) in text.split(|byte| *byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if index == 0 && kind == Kind::Cgi && line.starts_with(b"HTTP/1.") {
            // A header as a server's own, which counts all the same.
            head.status = Some(status_of(line.get(9..).unwrap_or_default())?);
            continue;
        }
        // A line without a colon is no field, and is passed over, as in lighttpd.
        let Some(colon) = line.iter().position(|byte| *byte == b':').filter(|colon| *colon > 0) else { continue };
        let (name, value) = (&line[..colon], line[colon + 1..].trim_ascii_start());
        let is = |other: &str| name.eq_ignore_ascii_case(other.as_bytes());
        if is("Status") {
            head.status = Some(status_of(value)?);
            if kind == Kind::FastCgi {
                continue;
            }
        } else if is("Location") {
            moved = true;
        } else if is("Connection") {
            head.closes = !value.eq_ignore_ascii_case(b"Keep-Alive");
        } else if is("Content-Length") {
            let length = leading_number(value).ok_or("a Content-Length that isn't a number")?;
            if head.length.replace(length).is_some_and(|before| before != length) {
                return Err("two Content-Lengths".to_string());
            }
        } else if is("Transfer-Encoding") {
            // How the answer is framed is this server's to say.
            continue;
        }
        head.fields.push((name.to_vec(), value.to_vec()));
    }
    if moved && head.status.is_none() {
        head.status = Some(302);
    }
    Ok(head)
}

/// How the body of an answer is told from what follows it.
#[derive(Debug, PartialEq, Eq)]
enum Framing {
    /// There is none: a HEAD's, a 204, a 304.
    Bare,
    /// So many bytes are still to come.
    Exactly(u64),
    Chunked,
    /// It lasts until the connection closes.
    ToTheEnd,
}

/// A program's answer on its way to the client.
pub struct Reply<'a> {
    request: &'a Request,
    kind: Kind,
    /// The configuration's header fields, which come first.
    headers: Headers,
    head: Vec<u8>,
    framing: Option<Framing>,
    keep_alive: bool,
}

impl<'a> Reply<'a> {
    pub fn new(request: &'a Request, kind: Kind, headers: Headers) -> Reply<'a> {
        Reply { request, kind, headers, head: Vec::new(), framing: None, keep_alive: request.keep_alive }
    }

    /// Whether any of the answer has gone to the client.
    pub fn begun(&self) -> bool {
        self.framing.is_some()
    }

    /// Whether the program hasn't printed anything.
    pub fn silent(&self) -> bool {
        self.framing.is_none() && self.head.is_empty()
    }

    pub fn into_headers(self) -> Headers {
        self.headers
    }

    /// Takes what the program printed.
    fn take(&mut self, client: &mut Client, output: &[u8]) -> io::Result<()> {
        if self.framing.is_some() {
            return self.body(client, output);
        }
        self.head.extend_from_slice(output);
        match end_of_head(self.kind, &self.head) {
            End::At(end, body) => {
                let printed = std::mem::take(&mut self.head);
                self.begin(client, &printed[..end])?;
                self.body(client, &printed[body..])
            }
            End::NoHeader => self.headless(client),
            End::NotYet if self.head.len() > HEAD => Err(io::Error::other("its header has no end")),
            End::NotYet => Ok(()),
        }
    }

    /// Everything so far was the body, not a header.
    fn headless(&mut self, client: &mut Client) -> io::Result<()> {
        let printed = std::mem::take(&mut self.head);
        self.begin(client, b"")?;
        self.body(client, &printed)
    }

    fn begin(&mut self, client: &mut Client, head: &[u8]) -> io::Result<()> {
        let head = read_head(self.kind, head).map_err(|what| io::Error::other(format!("it printed {what}")))?;
        let mut headers = self.headers.clone();
        for (name, value) in &head.fields {
            headers.add(name, value);
        }
        let status = head.status.unwrap_or(200);
        let framing = if matches!(status, 204 | 205 | 304) {
            headers.remove("Content-Length");
            Framing::Bare
        } else if self.request.method == "HEAD" {
            Framing::Bare
        } else if let Some(length) = head.length {
            Framing::Exactly(length)
        } else if self.request.http11 {
            Framing::Chunked
        } else {
            Framing::ToTheEnd
        };
        self.keep_alive &= !head.closes && framing != Framing::ToTheEnd;
        if framing == Framing::Chunked {
            if !self.keep_alive {
                headers.set("Connection", "close");
            }
            headers.set("Transfer-Encoding", "chunked");
        }
        self.framing = Some(framing);
        client.queue(&response::head(self.request.http11, status, headers, self.keep_alive))
    }

    fn body(&mut self, client: &mut Client, bytes: &[u8]) -> io::Result<()> {
        match &mut self.framing {
            _ if bytes.is_empty() => Ok(()),
            None | Some(Framing::Bare) => Ok(()),
            Some(Framing::Exactly(left)) => {
                let count = usize::try_from(*left).unwrap_or(usize::MAX).min(bytes.len());
                if count < bytes.len() && *left > 0 {
                    log::say("a program printed more than its Content-Length: the rest is dropped");
                }
                *left -= count as u64;
                client.queue(&bytes[..count])
            }
            Some(Framing::Chunked) => {
                client.queue(format!("{:x}\r\n", bytes.len()).as_bytes())?;
                client.queue(bytes)?;
                client.queue(b"\r\n")
            }
            Some(Framing::ToTheEnd) => client.queue(bytes),
        }
    }

    /// The program has printed all it will: whether the connection can go on.
    pub fn finish(mut self, client: &mut Client) -> io::Result<bool> {
        if self.framing.is_none() {
            // A header without its end was a body in truth, as lighttpd takes it.
            self.headless(client)?;
        }
        match self.framing {
            Some(Framing::Chunked) => client.queue(b"0\r\n\r\n")?,
            Some(Framing::Exactly(left)) if left > 0 => {
                client.flush()?;
                return Err(io::Error::other(format!("a program printed {left} bytes less than its Content-Length")));
            }
            _ => {}
        }
        client.flush()?;
        Ok(self.keep_alive)
    }
}

/// A program at work, as [`traffic`] sees one.
pub trait Program {
    fn output(&self) -> RawFd;
    /// Where it takes its input, as long as what it was given isn't all written.
    fn waits(&self) -> Option<RawFd>;
    fn give(&mut self, body: &[u8]);
    /// The body is over.
    fn end_of_body(&mut self);
    /// Writes what it was given, as far as it takes it without waiting.
    fn push(&mut self) -> io::Result<()>;
    /// Adds what it has printed to `printed`, without waiting.
    fn read(&mut self, printed: &mut Vec<u8>) -> io::Result<Got>;
    /// Whether its process has ended, if it has one of its own.
    fn gone(&mut self) -> io::Result<bool>;
}

/// How long the two sides may take.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// The client, with nothing more of its body.
    pub stalled: Duration,
    /// The program, with nothing printed.
    pub silent: Duration,
}

/// Which side a request failed on.
#[derive(Debug)]
pub enum Failure {
    Client(io::Error),
    Program(io::Error),
}

/// Carries the body of `length` bytes from the client to `program` and its answer back, until its output ends: how much
/// of the body is still to come then.
pub fn traffic(
    client: &mut Client,
    program: &mut dyn Program,
    reply: &mut Reply,
    length: u64,
    patience: Patience,
) -> Result<u64, Failure> {
    let begun = Instant::now();
    let (mut body_left, mut from_client, mut from_program) = (length, begun, begun);
    let mut printed = Vec::new();
    if length == 0 {
        program.end_of_body();
    }
    loop {
        if body_left > 0 && program.waits().is_none() {
            if client.input.is_empty() && client.read_ready().map_err(Failure::Client)? == Got::End {
                return Err(Failure::Client(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "it went away in its request's body",
                )));
            }
            let count = client.input.len().min(PIECE).min(usize::try_from(body_left).unwrap_or(usize::MAX));
            if count > 0 {
                program.give(&client.input[..count]);
                client.input.drain(..count);
                (body_left, from_client) = (body_left - count as u64, Instant::now());
                if body_left == 0 {
                    program.end_of_body();
                }
            }
        }
        program.push().map_err(Failure::Program)?;
        printed.clear();
        match program.read(&mut printed).map_err(Failure::Program)? {
            Got::Some => {
                from_program = Instant::now();
                reply.take(client, &printed).map_err(|error| match error.kind() {
                    ErrorKind::Other => Failure::Program(error),
                    _ => Failure::Client(error),
                })?;
                continue;
            }
            Got::End => return Ok(body_left),
            Got::Nothing => {}
        }
        // What it has printed so far goes out while it goes on.
        client.flush().map_err(Failure::Client)?;
        let mut interests = vec![Interest::new(program.output(), READABLE)];
        match program.waits() {
            Some(input) => interests.push(Interest::new(input, WRITABLE)),
            None if body_left > 0 && !client.input.is_empty() => continue,
            None if body_left > 0 => interests.push(Interest::new(client.fd(), READABLE)),
            None => {}
        }
        if sys::wait(&mut interests, Duration::from_secs(1)).map_err(Failure::Program)? > 0 {
            continue;
        }
        let late = |what: &str| io::Error::new(ErrorKind::TimedOut, what);
        if body_left > 0 && program.waits().is_none() {
            let seconds = begun.elapsed().as_secs();
            let slow = seconds > 60 && length - body_left < seconds * LEAST_RATE;
            if slow || from_client.elapsed() > patience.stalled {
                return Err(Failure::Client(late("its request's body doesn't come")));
            }
            from_program = Instant::now();
        } else if from_program.elapsed() > LEFT_OPEN && program.gone().map_err(Failure::Program)? {
            return Ok(body_left);
        } else if from_program.elapsed() > patience.silent {
            return Err(Failure::Program(late("it prints nothing")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_ends_where_lighttpd_ends_it() {
        use End::*;
        for (output, cgi, fastcgi) in [
            ("", NotYet, NotYet),
            ("A: b\r\n\r\nbody", At(6, 8), At(6, 8)),
            ("A: b\n\nbody", At(5, 6), At(5, 6)),
            ("A: b\r\n\nbody", At(6, 7), At(6, 7)),
            ("A: b\r\n", NotYet, NotYet),
            ("<html>\nx: y\n\n", NoHeader, At(12, 13)),
            ("\nbody", NoHeader, NotYet),
            ("no line at all", NotYet, NotYet),
            ("HTTP/1.0 200 OK\nA: b\n\n", At(21, 22), At(21, 22)),
        ] {
            assert_eq!(end_of_head(Kind::Cgi, output.as_bytes()), cgi, "{output:?}");
            assert_eq!(end_of_head(Kind::FastCgi, output.as_bytes()), fastcgi, "{output:?}");
        }
    }

    #[test]
    fn a_header_says_the_status_as_in_lighttpd() {
        let head = |kind, text: &str| read_head(kind, text.as_bytes());
        let cgi = head(Kind::Cgi, "Status: 404 Not Found\r\nContent-Type:  text/html\r\nno field\r\n").unwrap();
        assert_eq!(cgi.status, Some(404));
        assert_eq!(cgi.fields.len(), 2, "mod_cgi hands Status on to the client");
        assert_eq!(cgi.fields[1], (b"Content-Type".to_vec(), b"text/html".to_vec()));
        let fastcgi = head(Kind::FastCgi, "Status: 201 Created\r\nLocation: /x\r\n").unwrap();
        assert_eq!((fastcgi.status, fastcgi.fields.len()), (Some(201), 1), "and mod_fastcgi doesn't");
        assert_eq!(head(Kind::Cgi, "Location: /x\n").unwrap().status, Some(302));
        assert_eq!(head(Kind::Cgi, "HTTP/1.1 503 Busy\nConnection: close\n").unwrap().status, Some(503));
        assert!(head(Kind::Cgi, "Connection: close\n").unwrap().closes);
        assert!(!head(Kind::Cgi, "Connection: keep-alive\n").unwrap().closes);
        assert_eq!(head(Kind::Cgi, "Content-Length: 12\nTransfer-Encoding: chunked\n").unwrap().length, Some(12));
        for wrong in ["Status: ok\n", "Status: 7\n", "Content-Length: many\n", "Content-Length: 1\nContent-Length: 2\n"]
        {
            assert!(head(Kind::Cgi, wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_variables_are_lighttpd_s() {
        let head = b"PATCH /redfish/v1/x HTTP/1.1\r\nHost: BMC.example:8443\r\nContent-Type: a/b\r\nX-Auth-Token: t\r\nContent-Length: 3\r\n\r\n";
        let request = Request::parse(head).unwrap();
        let call = Call {
            request: &request,
            uri: b"/redfish/v1/x/",
            query: None,
            script_name: b"/redfish/v1/x/index.fcgi".to_vec(),
            path_info: Vec::new(),
            script_file: b"/web/redfish/v1/x/index.fcgi".to_vec(),
            root: "/web/",
            client: "10.0.2.2:5000".parse().unwrap(),
            listening: "0.0.0.0:443".parse().unwrap(),
            local: "10.0.2.15:443".parse().unwrap(),
        };
        let text = |variables: Variables| {
            let line = |(name, value): &(Vec<u8>, Vec<u8>)| format!("{}={}", name.escape_ascii(), value.escape_ascii());
            variables.iter().map(line).collect::<Vec<_>>()
        };
        assert_eq!(
            text(call.cgi(|name| (name == "LD_LIBRARY_PATH").then(|| "/lib".into()))),
            [
                "SERVER_SOFTWARE=",
                "SERVER_NAME=bmc.example",
                "GATEWAY_INTERFACE=CGI/1.1",
                "SERVER_PROTOCOL=HTTP/1.1",
                "SERVER_PORT=443",
                "SERVER_ADDR=0.0.0.0",
                "REQUEST_METHOD=PATCH",
                "REDIRECT_STATUS=200",
                "REQUEST_URI=/redfish/v1/x",
                "REMOTE_ADDR=10.0.2.2",
                "REMOTE_PORT=5000",
                "HTTPS=on",
                "CONTENT_LENGTH=3",
                "SCRIPT_FILENAME=/web/redfish/v1/x/index.fcgi",
                "SCRIPT_NAME=/redfish/v1/x/index.fcgi",
                "DOCUMENT_ROOT=/web/",
                "LD_LIBRARY_PATH=/lib",
                "HTTP_HOST=BMC.example:8443",
                "CONTENT_TYPE=a/b",
                "HTTP_X_AUTH_TOKEN=t",
                "HTTP_CONTENT_LENGTH=3",
            ]
        );
        assert_eq!(
            text(call.fastcgi()),
            [
                "SERVER_SOFTWARE=",
                "SERVER_NAME=bmc.example",
                "GATEWAY_INTERFACE=CGI/1.1",
                "SERVER_PORT=443",
                "SERVER_ADDR=10.0.2.15",
                "REMOTE_PORT=5000",
                "REMOTE_ADDR=10.0.2.2",
                "CONTENT_LENGTH=3",
                "SCRIPT_NAME=/redfish/v1/x/index.fcgi",
                "PATH_INFO=",
                "SCRIPT_FILENAME=/web/redfish/v1/x/index.fcgi",
                "DOCUMENT_ROOT=/web/",
                "REQUEST_URI=/redfish/v1/x",
                "REDIRECT_URI=/redfish/v1/x/",
                "QUERY_STRING=",
                "REQUEST_METHOD=PATCH",
                "REDIRECT_STATUS=200",
                "SERVER_PROTOCOL=HTTP/1.1",
                "HTTPS=on",
                "HTTP_HOST=BMC.example:8443",
                "CONTENT_TYPE=a/b",
                "HTTP_X_AUTH_TOKEN=t",
                "HTTP_CONTENT_LENGTH=3",
            ]
        );
    }
}
