//! The server: connections taken, each served by a thread of its own, and every request answered as lighttpd would with
//! the BMC's configuration, but for what README.md lists.

use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustls::{ServerConfig, ServerConnection};

use crate::cgi::{Cgi, Gate, Leftovers};
use crate::client::{Client, Got, PIECE};
use crate::config::Site;
use crate::fastcgi::{Exchange, FastCgi};
use crate::files::{self, Etags, Found};
use crate::log;
use crate::program::{Call, Failure, Kind, Patience, Reply, traffic};
use crate::request::{Refusal, Request};
use crate::response::{self, Headers};
use crate::sys::{self, Interest, READABLE};
use crate::text::find;
use crate::unpoisoned;
use crate::{uri, websocket};

/// How much of the BMC a client, or all of them, may take.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Connections at once, and how many of them one address may have, so that no single computer can take them all.
    pub connections: usize,
    pub per_address: usize,
    /// CGI programs at once.
    pub programs: usize,
    /// A request's head, in bytes.
    pub head: usize,
    /// How long TLS's handshake may take, and a request's head once it has begun.
    pub head_within: Duration,
    /// How long a connection may wait for its next request.
    pub idle: Duration,
    /// How long a client may take over a piece of its answer, or leave its request's body without a byte.
    pub stalled: Duration,
    /// How long a program may print nothing: a firmware upload's checks take minutes.
    pub silent: Duration,
    /// How long a request waits for a place among the CGI programs.
    pub place: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connections: 32,
            per_address: 24,
            programs: 8,
            head: 16 * 1024,
            head_within: Duration::from_secs(20),
            idle: Duration::from_secs(15),
            stalled: Duration::from_secs(60),
            silent: Duration::from_secs(600),
            place: Duration::from_secs(30),
        }
    }
}

// A fault of this server's own in one connection is to end that connection's thread alone, which only unwinding does.
const _: () = assert!(cfg!(panic = "unwind"), "built so that a fault in one connection ends the whole server");

/// What a connection's thread may use of the stack. Its buffers aren't on it.
const STACK: usize = 128 * 1024;
/// So much of a body nobody wanted is read and dropped to keep the connection.
const SMALL: u64 = 64 * 1024;

/// The connections there are.
#[derive(Default)]
struct Slots {
    list: Mutex<Vec<Slot>>,
    freed: Condvar,
}

struct Slot {
    number: u64,
    address: IpAddr,
    socket: Arc<TcpStream>,
    /// Since when it has waited for its client to ask something, in or before its first request too.
    idle: Option<Instant>,
}

/// A connection's own place, given back when its thread is done, however it is done.
struct Place<'a> {
    slots: &'a Slots,
    number: u64,
}

impl Slots {
    /// Takes a connection in, if there is room or can be made: the one that has waited longest for its client is closed
    /// for it.
    fn admit(&self, number: u64, address: IpAddr, socket: &Arc<TcpStream>, limits: &Limits) -> bool {
        let full = |list: &mut Vec<Slot>| {
            list.len() >= limits.connections
                || list.iter().filter(|slot| slot.address == address).count() >= limits.per_address
        };
        let mut list = unpoisoned(&self.list);
        if full(&mut list) {
            let crowd = list.iter().filter(|slot| slot.address == address).count() >= limits.per_address;
            let waiting = list.iter().filter(|slot| !crowd || slot.address == address);
            let longest = waiting.filter_map(|slot| Some((slot.idle?, slot))).min_by_key(|(since, _)| *since);
            let Some((_, slot)) = longest else { return false };
            // Its thread wakes with the connection's end and gives its place back. If the socket is gone already, it is
            // about to.
            let _ = slot.socket.shutdown(std::net::Shutdown::Both);
            let waited = self.freed.wait_timeout_while(list, Duration::from_secs(1), |list| full(list));
            list = waited.unwrap_or_else(PoisonError::into_inner).0;
            if full(&mut list) {
                return false;
            }
        }
        list.push(Slot { number, address, socket: socket.clone(), idle: Some(Instant::now()) });
        true
    }
}

impl Place<'_> {
    fn idle(&self, idle: bool) {
        if let Some(slot) = unpoisoned(&self.slots.list).iter_mut().find(|slot| slot.number == self.number) {
            slot.idle = idle.then(Instant::now);
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        unpoisoned(&self.slots.list).retain(|slot| slot.number != self.number);
        self.slots.freed.notify_all();
    }
}

/// Where a connection comes from and came to.
#[derive(Clone, Copy)]
struct Ends {
    client: SocketAddr,
    listening: SocketAddr,
    local: SocketAddr,
}

pub struct Listener {
    pub socket: TcpListener,
    pub address: SocketAddr,
    /// HTTPS, and not plain HTTP.
    pub secure: bool,
}

pub struct Server {
    site: Site,
    limits: Limits,
    tls: Arc<ServerConfig>,
    slots: Slots,
    gate: Arc<Gate>,
    leftovers: Leftovers,
    fastcgi: FastCgi,
    etags: Etags,
}

/// The sockets `site` is to be served on: HTTPS's, and at the same addresses plain HTTP's. The script starts a server
/// right after it killed one, whose port may not be free for a moment yet.
pub fn listeners(site: &Site) -> Result<Vec<Listener>, String> {
    let plain =
        site.ports.http.map(|port| site.ports.https.iter().map(move |at| (SocketAddr::new(at.ip(), port), false)));
    let end = Instant::now() + Duration::from_secs(5);
    let secure = site.ports.https.iter().map(|at| (*at, true));
    let listen = |(address, secure)| loop {
        match sys::listen(address) {
            Ok(socket) => {
                // The port it got, for a test that asks for any.
                let address = socket.local_addr().map_err(|error| format!("{address}: {error}"))?;
                return Ok(Listener { socket, address, secure });
            }
            Err(error) if error.kind() == ErrorKind::AddrInUse && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(format!("it can't listen on {address}: {error}")),
        }
    };
    secure.chain(plain.into_iter().flatten()).map(listen).collect()
}

fn gone(error: &io::Error) -> bool {
    use ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected, UnexpectedEof};
    matches!(error.kind(), BrokenPipe | ConnectionAborted | ConnectionReset | NotConnected | UnexpectedEof)
}

impl Server {
    pub fn new(site: Site, tls: Arc<ServerConfig>, limits: Limits) -> Server {
        Server {
            fastcgi: FastCgi::new(&site.fastcgi_socket, &site.fastcgi_program),
            gate: Arc::new(Gate::new(limits.programs)),
            slots: Slots::default(),
            leftovers: Leftovers::default(),
            etags: Etags::default(),
            site,
            limits,
            tls,
        }
    }

    /// Serves `listeners` for as long as `wanted` says so, which it is asked about every second.
    pub fn run(self: &Arc<Server>, listeners: &[Listener], wanted: impl Fn() -> bool) {
        // lighttpd starts it with itself, so the first Redfish request needn't wait for it.
        if let Err(error) = self.fastcgi.connect() {
            log::say(format_args!("Redfish isn't there: {error}"));
        }
        let mut number = 0;
        while wanted() {
            self.leftovers.tend();
            let mut interests: Vec<_> =
                listeners.iter().map(|listener| Interest::new(listener.socket.as_raw_fd(), READABLE)).collect();
            if let Err(error) = sys::wait(&mut interests, Duration::from_secs(1)) {
                log::say(format_args!("waiting for connections failed: {error}"));
                std::thread::sleep(Duration::from_secs(1));
            }
            for (listener, _) in listeners.iter().zip(&interests).filter(|(_, interest)| interest.ready) {
                match listener.socket.accept() {
                    Ok((socket, client)) => {
                        number += 1;
                        self.take(number, socket, client, listener);
                    }
                    Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(error) if gone(&error) => {}
                    Err(error) => {
                        // Out of files or memory, most likely: it passes as connections end.
                        log::fault(format_args!("a connection couldn't be taken: {error}"));
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn take(self: &Arc<Server>, number: u64, socket: TcpStream, client: SocketAddr, listener: &Listener) {
        let socket = Arc::new(socket);
        if !self.slots.admit(number, client.ip(), &socket, &self.limits) {
            log::fault(format_args!("no room for a connection from {client}: too many are at work"));
            return;
        }
        let (server, listening, secure) = (self.clone(), listener.address, listener.secure);
        let serve = move || {
            let place = Place { slots: &server.slots, number };
            match server.serve(&place, socket, client, listening, secure) {
                Err(error) if gone(&error) => {}
                Err(error) => log::fault(format_args!("the connection from {client}: {error}")),
                Ok(()) => {}
            }
        };
        if let Err(error) = std::thread::Builder::new().stack_size(STACK).spawn(serve) {
            // The closure is gone with its place's number, so the place is given back here.
            drop(Place { slots: &self.slots, number });
            log::say(format_args!("a thread can't be started: {error}"));
        }
    }

    fn serve(
        &self,
        place: &Place,
        socket: Arc<TcpStream>,
        client: SocketAddr,
        listening: SocketAddr,
        secure: bool,
    ) -> io::Result<()> {
        let ends = Ends { client, listening, local: socket.local_addr()? };
        sys::keep_alive(&socket)?;
        let tls = if secure { Some(ServerConnection::new(self.tls.clone()).map_err(io::Error::other)?) } else { None };
        let mut client = Client::new(socket, tls, self.limits.stalled)?;
        client.handshake(self.limits.head_within)?;
        let mut first = true;
        while let Some(head) = self.head(&mut client, first)? {
            place.idle(false);
            let goes_on = match (head, secure) {
                (Head::TooLong, _) => self.refuse(&mut client, Refusal { status: 414, http11: false })?,
                (Head::Whole(head), true) => self.answer(&mut client, &head, ends)?,
                (Head::Whole(head), false) => self.send_on(&mut client, &head, ends)?,
            };
            place.idle(true);
            first = false;
            if !goes_on {
                break;
            }
        }
        client.close();
        Ok(())
    }

    /// The next request's head, or nothing once the client has none or takes too long over it.
    fn head(&self, client: &mut Client, first: bool) -> io::Result<Option<Head>> {
        let mut end = Instant::now() + if client.input.is_empty() { self.limits.idle } else { self.limits.head_within };
        let mut seen = 0;
        loop {
            if !first && seen == 0 && client.input.starts_with(b"\r\n") {
                // Some send an empty line after a body that isn't part of it.
                client.input.drain(..2);
            }
            let end_of_head = find(&client.input[seen..], b"\r\n\r\n").map(|at| seen + at + 4);
            if end_of_head.unwrap_or(client.input.len()) > self.limits.head {
                return Ok(Some(Head::TooLong));
            }
            if let Some(end) = end_of_head {
                return Ok(Some(Head::Whole(client.input.drain(..end).collect())));
            }
            seen = client.input.len().saturating_sub(3);
            let begun = !client.input.is_empty();
            match client.fill(end)? {
                Got::Some if !begun => end = Instant::now() + self.limits.head_within,
                Got::Some => {}
                Got::Nothing | Got::End => return Ok(None),
            }
        }
    }

    /// Answers a request that isn't one.
    fn refuse(&self, client: &mut Client, refusal: Refusal) -> io::Result<bool> {
        let page = response::error_page(refusal.status);
        let mut headers = Headers::default();
        headers.set("Content-Type", "text/html");
        headers.set("Content-Length", &page.len().to_string());
        client.queue(&response::head(refusal.http11, refusal.status, headers, false))?;
        client.queue(page.as_bytes())?;
        client.flush()?;
        Ok(false)
    }

    /// Plain HTTP: whatever is asked, the same address over HTTPS.
    fn send_on(&self, client: &mut Client, head: &[u8], ends: Ends) -> io::Result<bool> {
        let request = match Request::parse(head) {
            Ok(request) => request,
            // The body a chunked or a sizeless one may have is of no interest here, but what to send it to is.
            Err(refusal) => return self.refuse(client, refusal),
        };
        let mut to = b"https://".to_vec();
        if request.host.is_empty() {
            to.extend_from_slice(host_of(ends.local).as_bytes());
        } else {
            to.extend_from_slice(uri::without_port(&request.host));
        }
        if let Some(port) = self.site.ports.https.first().map(SocketAddr::port).filter(|port| *port != 443) {
            to.extend_from_slice(format!(":{port}").as_bytes());
        }
        if !request.uri.starts_with(b"/") {
            to.push(b'/');
        }
        to.extend_from_slice(&request.uri);
        let mut headers = Headers::default();
        headers.add(b"Location", &to);
        headers.set("Content-Length", "0");
        client.queue(&response::head(request.http11, 301, headers, false))?;
        client.flush()?;
        Ok(false)
    }

    /// Answers a request over HTTPS: whether the connection goes on.
    fn answer(&self, client: &mut Client, head: &[u8], ends: Ends) -> io::Result<bool> {
        let request = match Request::parse(head) {
            Ok(request) => request,
            Err(refusal) => return self.refuse(client, refusal),
        };
        let rewritten = uri::rewrite(without_fragment(&request.uri));
        let address = rewritten.as_deref().unwrap_or(without_fragment(&request.uri));
        let (raw, query) = match address.iter().position(|byte| *byte == b'?') {
            Some(at) => (&address[..at], Some(&address[at + 1..])),
            None => (address, None),
        };
        let path = uri::path(raw);
        let headers = Headers::of(self.site.headers(&path, query.unwrap_or_default()));
        if websocket::asked(&request) {
            return self.console(client, &request, headers);
        }
        let call = |script_name: Vec<u8>, path_info: Vec<u8>, script_file: Vec<u8>| Call {
            request: &request,
            uri: address,
            query,
            script_name,
            path_info,
            script_file,
            root: &self.site.root,
            client: ends.client,
            listening: ends.listening,
            local: ends.local,
        };
        let ends_in = |path: &[u8], endings: &[String]| endings.iter().any(|ending| path.ends_with(ending.as_bytes()));
        if ends_in(&path, &self.site.fastcgi) {
            // Its programs needn't be there as files.
            let file = [self.site.root.as_bytes(), &path[1..]].concat();
            return self.redfish(client, &call(path, Vec::new(), file), headers);
        }
        if request.method == "OPTIONS" && raw == b"*" {
            return self.options(client, &request, headers);
        }
        match files::find(&self.site, &path) {
            Found::Folder => {
                let mut to = b"https://".to_vec();
                match request.host.is_empty() {
                    true => to.extend_from_slice(host_of(ends.local).as_bytes()),
                    false => to.extend_from_slice(&request.host.to_ascii_lowercase()),
                }
                to.extend_from_slice(&path);
                to.push(b'/');
                if let Some(query) = query {
                    to.push(b'?');
                    to.extend_from_slice(query);
                }
                let mut headers = headers;
                headers.add(b"Location", &to);
                if request.method != "HEAD" {
                    headers.set("Content-Length", "0");
                }
                client.queue(&response::head(request.http11, 301, headers, request.keep_alive))?;
                client.flush()?;
                self.after(client, &request, request.keep_alive, request.length)
            }
            Found::File { file, name, rest, regular } => {
                if ends_in(&file, &self.site.fastcgi) {
                    return self.redfish(client, &call(name, rest, file), headers);
                }
                if let Some((_, handler)) =
                    self.site.cgi.iter().find(|(ending, _)| file.ends_with(ending.as_bytes())).filter(|_| regular)
                {
                    return self.cgi(client, &call(name, rest, file), handler, headers);
                }
                let served = matches!(request.method, "GET" | "HEAD" | "POST") && !ends_in(&file, &self.site.excluded);
                match (request.method, self.site.mime_type(&file)) {
                    ("OPTIONS", _) => return self.options(client, &request, headers),
                    (_, Some(kind)) if served && regular => {
                        self.etags.send(client, &request, kind, &file, headers)?;
                    }
                    _ => files::error(client, &request, if served { 404 } else { 403 }, headers)?,
                }
                self.after(client, &request, request.keep_alive, request.length)
            }
            Found::Not(status) => {
                files::error(client, &request, status, headers)?;
                self.after(client, &request, request.keep_alive, request.length)
            }
        }
    }

    fn options(&self, client: &mut Client, request: &Request, mut headers: Headers) -> io::Result<bool> {
        headers.set("Allow", "OPTIONS, GET, HEAD, POST");
        headers.set("Content-Length", "0");
        client.queue(&response::head(request.http11, 200, headers, request.keep_alive))?;
        client.flush()?;
        self.after(client, request, request.keep_alive, request.length)
    }

    /// The answer is out, and `left` bytes of the request's body aren't taken: whether the connection goes on.
    fn after(&self, client: &mut Client, request: &Request, goes_on: bool, left: u64) -> io::Result<bool> {
        // A client that waits for the 100 it asked for won't send the body any more.
        if !goes_on || left > SMALL || left > 0 && request.lists("Expect", "100-continue") {
            return Ok(false);
        }
        client.discard(left, Duration::from_secs(5))
    }

    /// Reads the request's body up to a piece, all of a smaller one, before a program is started for it: a client that
    /// is slow over a few bytes doesn't keep one from the others, above all the one that answers all of Redfish.
    fn beginning(&self, client: &mut Client, request: &Request) -> io::Result<()> {
        let wanted = usize::try_from(request.length).unwrap_or(usize::MAX).min(PIECE);
        if client.input.is_empty() && request.length > 0 && request.http11 && request.lists("Expect", "100-continue") {
            client.queue(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            client.flush()?;
        }
        let end = Instant::now() + self.limits.stalled;
        while client.input.len() < wanted {
            match client.fill(end)? {
                Got::Some => {}
                Got::Nothing => return Err(io::Error::new(ErrorKind::TimedOut, "its request's body doesn't come")),
                Got::End => return Err(ErrorKind::UnexpectedEof.into()),
            }
        }
        Ok(())
    }

    fn patience(&self) -> Patience {
        Patience { stalled: self.limits.stalled, silent: self.limits.silent }
    }

    /// A program failed: `status`, if its answer hasn't begun. The connection goes on if nothing of the request is left in
    /// it.
    fn failed(
        &self,
        client: &mut Client,
        call: &Call,
        reply: Reply,
        status: u16,
        error: &io::Error,
    ) -> io::Result<bool> {
        log::say(format_args!("{}: {error}", String::from_utf8_lossy(&call.script_name)));
        if reply.begun() {
            return Err(io::Error::other("its answer broke off"));
        }
        let request =
            Request { keep_alive: call.request.keep_alive && call.request.length == 0, ..call.request.clone() };
        files::error(client, &request, status, reply.into_headers())?;
        Ok(request.keep_alive)
    }

    fn cgi(&self, client: &mut Client, call: &Call, handler: &str, headers: Headers) -> io::Result<bool> {
        self.beginning(client, call.request)?;
        let mut reply = Reply::new(call.request, Kind::Cgi, headers);
        let Some(pass) = self.gate.enter(self.limits.place) else {
            return self.failed(client, call, reply, 503, &io::Error::other("too many programs are at work"));
        };
        let mut program = match Cgi::start(call, handler, pass) {
            Ok(program) => program,
            Err(error) => return self.failed(client, call, reply, 500, &error),
        };
        match traffic(client, &mut program, &mut reply, call.request.length, self.patience()) {
            Ok(left) => {
                let silent = reply.silent();
                // One that printed something has said all there is, so its end isn't waited for.
                let within = Duration::from_millis(if silent { 5000 } else { 0 });
                let ended = program.ended(&self.leftovers, within)?;
                if silent {
                    // Nothing printed is an empty answer, and lighttpd's 200 for it, where lighttpd itself says 200 or
                    // 500 by a race between the program's end and its output's.
                    if ended.is_some_and(|status| status.signal().is_some()) {
                        return self.failed(
                            client,
                            call,
                            reply,
                            500,
                            &io::Error::other("it was killed, with nothing printed"),
                        );
                    }
                    let mut headers = reply.into_headers();
                    headers.set("Content-Length", "0");
                    client.queue(&response::head(call.request.http11, 200, headers, call.request.keep_alive))?;
                    client.flush()?;
                    return self.after(client, call.request, call.request.keep_alive, left);
                }
                let goes_on = reply.finish(client)?;
                self.after(client, call.request, goes_on, left)
            }
            Err(Failure::Client(error)) => {
                // Not even the end of its input: what it got of a body cut short must not look like all of it.
                program.stop(&self.leftovers);
                Err(error)
            }
            Err(Failure::Program(error)) => {
                program.stop(&self.leftovers);
                let status = if error.kind() == ErrorKind::TimedOut { 504 } else { 500 };
                self.failed(client, call, reply, status, &error)
            }
        }
    }

    fn redfish(&self, client: &mut Client, call: &Call, headers: Headers) -> io::Result<bool> {
        self.beginning(client, call.request)?;
        let mut reply = Reply::new(call.request, Kind::FastCgi, headers);
        let mut program = match self.fastcgi.connect() {
            Ok(stream) => Exchange::new(stream, &call.fastcgi()),
            Err(error) => return self.failed(client, call, reply, 503, &error),
        };
        match traffic(client, &mut program, &mut reply, call.request.length, self.patience()) {
            Ok(_) if !reply.begun() => {
                self.failed(client, call, reply, 500, &io::Error::other("it answered without a header"))
            }
            Ok(left) => {
                let goes_on = reply.finish(client)?;
                self.after(client, call.request, goes_on, left)
            }
            Err(Failure::Client(error)) => Err(error),
            // Not asked again: the request may be what ended it, as `/x.fcgi` does.
            Err(Failure::Program(error)) => {
                let status = if error.kind() == ErrorKind::TimedOut { 504 } else { 503 };
                self.failed(client, call, reply, status, &error)
            }
        }
    }

    fn console(&self, client: &mut Client, request: &Request, headers: Headers) -> io::Result<bool> {
        let head = match websocket::accepted(request) {
            Ok(head) => head,
            Err(status) => {
                files::error(client, request, status, headers)?;
                return Ok(false);
            }
        };
        let console = match TcpStream::connect_timeout(&self.site.console, Duration::from_secs(8)) {
            Ok(console) => console,
            Err(error) => {
                log::say(format_args!("the console server doesn't answer: {error}"));
                files::error(client, &Request { keep_alive: false, ..request.clone() }, 503, headers)?;
                return Ok(false);
            }
        };
        console.set_nodelay(true)?;
        client.queue(head.as_bytes())?;
        client.flush()?;
        websocket::tunnel(client, &console)?;
        Ok(false)
    }
}

enum Head {
    Whole(Vec<u8>),
    TooLong,
}

fn without_fragment(uri: &[u8]) -> &[u8] {
    uri.split(|byte| *byte == b'#').next().unwrap_or(uri)
}

/// `address`'s host as an URL writes one.
fn host_of(address: SocketAddr) -> String {
    match address.ip() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_in_one_connection_gives_its_place_back_and_leaves_the_others_theirs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = Arc::new(TcpStream::connect(listener.local_addr().unwrap()).unwrap());
        let slots = Arc::new(Slots::default());
        let limits = Limits { connections: 2, per_address: 2, ..Limits::default() };
        let address = IpAddr::from([127, 0, 0, 1]);
        for number in [1, 2] {
            assert!(slots.admit(number, address, &socket, &limits));
            let place = Place { slots: &slots, number };
            place.idle(false);
            // Its thread goes on.
            std::mem::forget(place);
        }
        assert!(!slots.admit(3, address, &socket, &limits), "both at work, and room for two");

        let its = slots.clone();
        let faulty = std::thread::spawn(move || {
            let place = Place { slots: &its, number: 1 };
            place.idle(false);
            // It holds the list as it goes wrong, the worst it can do to the others.
            let _list = its.list.lock().unwrap();
            panic!("a fault, made for this test");
        });
        assert!(faulty.join().is_err());
        assert!(slots.admit(3, address, &socket, &limits), "its place is free");
        let there: Vec<u64> = unpoisoned(&slots.list).iter().map(|slot| slot.number).collect();
        assert_eq!(there, [2, 3]);
    }
}
