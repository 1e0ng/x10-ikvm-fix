//! The server on this computer, with a folder of its own and stand-ins for all that the firmware has: its configuration
//! (fixtures/lighttpd.conf), its programs (examples/bmc-web-standin.rs) and its console's server. Nothing here waits for
//! a time to pass and then expects something to have happened: it waits until it has, or fails after minutes.

mod common;

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bmc_web::config::Site;
use bmc_web::ports::Ports;
use bmc_web::server::{Limits, Server, listeners};
use bmc_web::tls;
use common::{Answer, Connection};

static PROGRAMS: LazyLock<HashMap<String, String>> = LazyLock::new(built);
static STANDIN: LazyLock<String> = LazyLock::new(|| PROGRAMS["bmc-web-standin"].clone());
static SERVER: LazyLock<String> = LazyLock::new(|| PROGRAMS["bmc-web"].clone());
const PEM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/server.pem");

/// This crate's programs, each an example in name alone (Cargo.toml), and where each is. cargo says it, having built them
/// if they weren't: where it puts a program and where it puts a test, only its own version knows.
fn built() -> HashMap<String, String> {
    let said = Command::new(std::env::var("CARGO").expect("cargo sets it"))
        .args(["build", "--quiet", "--locked", "-p", "bmc-web", "--examples", "--message-format=json"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(said.status.success(), "{}", String::from_utf8_lossy(&said.stderr));
    let lines = String::from_utf8(said.stdout).unwrap();
    let messages = lines.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    let programs = messages.filter_map(|message| {
        let path = message["executable"].as_str()?.to_string();
        Some((message["target"]["name"].as_str()?.to_string(), path))
    });
    programs.collect()
}

/// A folder of a test's own, gone when the test is. Its path is short: a unix socket's may have 103 bytes on macOS.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        let name = format!("bmcweb-{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(path.join("web/cgi")).unwrap();
        std::fs::create_dir_all(path.join("web/redfish/v1")).unwrap();
        // As macOS's /var is a link: the programs say their folder by its real name.
        Folder(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.0.join(name), content).unwrap();
    }

    fn program(&self, name: &str) {
        std::os::unix::fs::symlink(&*STANDIN, self.0.join("web/cgi").join(name)).unwrap();
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(name)).ok()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Whatever is left is in the system's own temporary folder.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Waits until `there` gives something.
fn eventually<T>(what: &str, mut there: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(found) = there() {
            return found;
        }
        assert!(Instant::now() < end, "{what} never happened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The server at work in this process.
struct Bmc {
    folder: Folder,
    https: SocketAddr,
    http: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Bmc {
    fn drop(&mut self) {
        // The FastCGI program goes on after its server, for the next one, as on the BMC. Its last request here ends it.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.get("/redfish/v1/die.fcgi?")));
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn quick() -> Limits {
    // Ample for a busy machine, and still short enough to wait for.
    Limits { place: Duration::from_secs(60), ..Limits::default() }
}

impl Bmc {
    fn start(limits: Limits) -> Bmc {
        Bmc::with(limits, "[::1]:9".parse().unwrap())
    }

    fn with(limits: Limits, console: SocketAddr) -> Bmc {
        let folder = Folder::new();
        for name in ["env", "echo", "count", "say", "big", "silent", "killed", "hang", "deaf", "leaves"] {
            folder.program(&format!("{name}.cgi"));
        }
        let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let ports = Ports { https: vec![any], http: Some(0), pem: PEM.into() };
        let mut site = Site::parse(include_str!("fixtures/lighttpd.conf"), |_| Ok(ports)).unwrap();
        site.root = format!("{}/web/", folder.0.display());
        site.fastcgi_socket = folder.0.join("fcgi.socket-0");
        site.fastcgi_program = STANDIN.as_str().into();
        site.console = console;
        let listeners = listeners(&site).unwrap();
        let at = |secure: bool| listeners.iter().find(|listener| listener.secure == secure).unwrap().address;
        let (https, http) = (at(true), at(false));
        site.ports.https = vec![https];
        let server = Arc::new(Server::new(site, tls::config(tls::load(Path::new(PEM)).unwrap()).unwrap(), limits));
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let run = move || server.run(&listeners, || !stopped.load(Ordering::Relaxed));
        Bmc { folder, https, http, stop, thread: Some(std::thread::spawn(run)) }
    }

    fn open(&self) -> Connection {
        Connection::open(self.https, Some(&common::tls())).expect("a connection")
    }

    fn ask(&self, request: &str) -> Answer {
        self.open().ask(request).unwrap_or_else(|error| panic!("{request}: {error}"))
    }

    fn get(&self, uri: &str) -> Answer {
        self.ask(&format!("GET {uri} HTTP/1.1\r\nHost: bmc\r\n\r\n"))
    }

    fn post(&self, uri: &str, body: &[u8]) -> Answer {
        let mut connection = self.open();
        let head = format!("POST {uri} HTTP/1.1\r\nHost: bmc\r\nContent-Length: {}\r\n\r\n", body.len());
        connection.send(&[head.as_bytes(), body].concat()).unwrap();
        connection.answer("POST").unwrap()
    }
}

fn hexadecimal(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn pattern(count: usize) -> Vec<u8> {
    (0..count).map(|at| (at % 251) as u8).collect()
}

#[test]
fn a_file_is_sent_with_the_configuration_s_headers_and_its_content_s_etag() {
    let bmc = Bmc::start(quick());
    bmc.folder.write("web/a.html", "<p>a</p>");
    bmc.folder.write("web/b.html", "<p>b</p>");
    let a = bmc.get("/a.html");
    assert_eq!((a.status, a.text().as_str()), (200, "<p>a</p>"));
    let names: Vec<&str> = a.headers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Strict-Transport-Security",
            "X-XSS-Protection",
            "X-Frame-Options",
            "X-Content-Type-Options",
            "Content-Type",
            "Accept-Ranges",
            "ETag",
            "Last-Modified",
            "Content-Length",
            "Date",
        ],
        "and no Server"
    );
    assert_eq!(a.header("Content-Type"), Some("text/html"));
    let etag = a.header("ETag").unwrap();
    assert_ne!(Some(etag), bmc.get("/b.html").header("ETag"), "another content of the same size and time");
    let again = bmc.ask(&format!("GET /a.html HTTP/1.1\r\nHost: bmc\r\nIf-None-Match: {etag}\r\n\r\n"));
    assert_eq!((again.status, again.header("Content-Length")), (304, None));
    bmc.folder.write("web/a.html", "<p>c</p>");
    let changed = bmc.ask(&format!("GET /a.html HTTP/1.1\r\nHost: bmc\r\nIf-None-Match: {etag}\r\n\r\n"));
    assert_eq!((changed.status, changed.text().as_str()), (200, "<p>c</p>"));
    let head = bmc.ask("HEAD /a.html HTTP/1.1\r\nHost: bmc\r\n\r\n");
    assert_eq!((head.status, head.header("Content-Length")), (200, Some("8")));
}

#[test]
fn parts_of_a_file_are_sent_as_asked() {
    let bmc = Bmc::start(quick());
    let content = pattern(100_000);
    bmc.folder.write("web/a.bin", &content);
    let part = |range: &str| bmc.ask(&format!("GET /a.bin HTTP/1.1\r\nHost: bmc\r\nRange: bytes={range}\r\n\r\n"));
    let middle = part("40000-59999");
    assert_eq!((middle.status, middle.header("Content-Range")), (206, Some("bytes 40000-59999/100000")));
    assert!(middle.body == content[40_000..60_000]);
    let two = part("0-1,-1");
    assert_eq!(two.header("Content-Type"), Some("multipart/byteranges; boundary=fkj49sn38dcn3"));
    let kind = "application/octet-stream";
    let framed = |range: &str, bytes: &[u8]| {
        let head =
            format!("\r\n--fkj49sn38dcn3\r\nContent-Range: bytes {range}/100000\r\nContent-Type: {kind}\r\n\r\n");
        [head.as_bytes(), bytes].concat()
    };
    let whole =
        [framed("0-1", &content[..2]), framed("99999-99999", &content[99_999..]), b"\r\n--fkj49sn38dcn3--\r\n".into()];
    assert!(two.body == whole.concat(), "{}", two.text());
    assert_eq!(part("100000-").status, 416);
}

#[test]
fn nothing_outside_the_web_folder_is_reached() {
    let bmc = Bmc::start(quick());
    bmc.folder.write("secret.html", "secret");
    bmc.folder.write("web/a.html", "a");
    for uri in [
        "/../secret.html",
        "/%2e%2e/secret.html",
        "/cgi/../../secret.html",
        "/cgi/..%2f..%2fsecret.html",
        "/..%5csecret.html",
        "/..\\secret.html",
        "/%252e%252e/secret.html",
        "/a.html%00/../../secret.html",
        "//../secret.html",
        "/./.././secret.html",
    ] {
        let answer = bmc.get(uri);
        assert!(matches!(answer.status, 400 | 403 | 404), "{uri}: {}", answer.status);
        assert!(!answer.text().contains("secret"), "{uri}");
    }
}

#[test]
fn a_folder_is_sent_on_and_an_index_file_found() {
    let bmc = Bmc::start(quick());
    let folder = bmc.get("/cgi?a=1");
    assert_eq!((folder.status, folder.header("Location")), (301, Some("https://bmc/cgi/?a=1")));
    assert_eq!(bmc.get("/cgi/").status, 404, "a folder without an index file");
    bmc.folder.program("url_redirect.cgi");
    assert_eq!(bmc.get("/").status, 200, "the configuration's second index file, though it says nothing");
    let excluded = bmc.get("/nothing.html");
    assert_eq!((excluded.status, excluded.header("Content-Type")), (404, Some("text/html")));
    assert!(excluded.text().contains("404 - Not Found"));
}

#[test]
fn a_cgi_program_starts_with_lighttpd_s_variables_alone() {
    let bmc = Bmc::start(quick());
    let answer = bmc.ask(
        "GET /cgi/env.cgi/more/%41?q=%20 HTTP/1.1\r\nHost: BMC:8443\r\nCookie: a=b\r\nX-A1: c\r\nContent-Type: d\r\n\r\n",
    );
    assert_eq!((answer.status, answer.header("Content-Type")), (200, Some("text/plain")));
    let (root, port) = (bmc.folder.0.display(), bmc.https.port());
    let text = answer.text();
    let (mut lines, last): (Vec<&str>, &str) = match text.trim_end().rsplit_once('\n') {
        Some((before, last)) => (before.lines().collect(), last),
        None => panic!("{text}"),
    };
    assert_eq!(last, format!("in {root}/web/cgi as [\"{root}/web/cgi/env.cgi\"]"));
    // The client's own port, and what macOS puts into every program.
    lines.retain(|line| !line.starts_with("REMOTE_PORT=") && !line.starts_with("__CF_USER_TEXT_ENCODING="));
    lines.sort_unstable();
    let expected = [
        "CONTENT_LENGTH=0".to_string(),
        "CONTENT_TYPE=d".to_string(),
        format!("DOCUMENT_ROOT={root}/web/"),
        "GATEWAY_INTERFACE=CGI/1.1".to_string(),
        "HTTPS=on".to_string(),
        "HTTP_COOKIE=a=b".to_string(),
        "HTTP_HOST=BMC:8443".to_string(),
        "HTTP_X_A1=c".to_string(),
        "PATH_INFO=/more/A".to_string(),
        "QUERY_STRING=q=%20".to_string(),
        "REDIRECT_STATUS=200".to_string(),
        "REMOTE_ADDR=127.0.0.1".to_string(),
        "REQUEST_METHOD=GET".to_string(),
        "REQUEST_URI=/cgi/env.cgi/more/%41?q=%20".to_string(),
        format!("SCRIPT_FILENAME={root}/web/cgi/env.cgi"),
        "SCRIPT_NAME=/cgi/env.cgi".to_string(),
        "SERVER_ADDR=127.0.0.1".to_string(),
        "SERVER_NAME=bmc".to_string(),
        format!("SERVER_PORT={port}"),
        "SERVER_PROTOCOL=HTTP/1.1".to_string(),
        "SERVER_SOFTWARE=".to_string(),
    ];
    // And the loader's two, if the server has them itself, as lighttpd does it: on Linux cargo gives its tests the first.
    let loader = ["LD_LIBRARY_PATH", "LD_PRELOAD"].map(|name| Some(format!("{name}={}", std::env::var(name).ok()?)));
    let mut expected: Vec<String> = expected.into_iter().chain(loader.into_iter().flatten()).collect();
    expected.sort_unstable();
    assert_eq!(lines, expected);
}

#[test]
fn a_body_goes_to_the_program_as_it_comes_and_whole() {
    let bmc = Bmc::start(quick());
    let body = pattern(3_000_000);
    let few = bmc.post("/cgi/echo.cgi", &body[..30_000]);
    assert_eq!((few.status, few.header("Transfer-Encoding")), (200, Some("chunked")));
    assert!(few.body == body[..30_000]);
    assert_eq!(bmc.post("/cgi/count.cgi", &body).text(), "begun 3000000 of 3000000");
    // The program answers the first bytes while the client still holds back the last.
    let mut connection = bmc.open();
    let head = format!("POST /cgi/count.cgi HTTP/1.1\r\nHost: bmc\r\nContent-Length: {}\r\n\r\n", body.len());
    connection.send(&[head.as_bytes(), &body[..100_000]].concat()).unwrap();
    assert_eq!(connection.head().unwrap().status, 200);
    connection.until(b"begun ").unwrap();
    connection.send(&body[100_000..]).unwrap();
    connection.until(b"3000000 of 3000000\r\n0\r\n\r\n").unwrap();
    assert_eq!(connection.ask("GET /cgi/silent.cgi HTTP/1.1\r\nHost: bmc\r\n\r\n").unwrap().status, 200, "and goes on");
}

#[test]
fn a_program_s_header_is_the_answer_s() {
    let bmc = Bmc::start(quick());
    let say = |text: &str| bmc.get(&format!("/cgi/say.cgi?{}", hexadecimal(text)));
    let answer = say("Status: 404 No such thing\r\nContent-Type: a/b\r\nSet-Cookie: x\r\nSet-Cookie: y\r\n\r\nno");
    assert_eq!((answer.status, answer.header("Content-Type"), answer.text().as_str()), (404, Some("a/b"), "no"));
    assert_eq!(answer.headers.iter().filter(|(name, _)| name == "Set-Cookie").count(), 2);
    let moved = say("Location: /elsewhere\n\n");
    assert_eq!((moved.status, moved.header("Location")), (302, Some("/elsewhere")));
    let short = say("Content-Length: 3\r\n\r\nabcdef");
    assert_eq!((short.header("Content-Length"), short.text().as_str()), (Some("3"), "abc"));
    assert_eq!(say("<p>no header</p>\n").text(), "<p>no header</p>\n");
    assert_eq!(say("no line's end").text(), "no line's end");
    let bare = say("Status: 204\r\n\r\nx");
    assert_eq!((bare.status, bare.header("Transfer-Encoding")), (204, None));
    let mut connection = bmc.open();
    let uri = format!("/cgi/say.cgi?{}", hexadecimal("A: b\r\n\r\nold"));
    connection.send(format!("GET {uri} HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").as_bytes()).unwrap();
    let old = connection.answer("GET").unwrap();
    assert_eq!((old.header("Transfer-Encoding"), old.text().as_str()), (None, "old"), "HTTP/1.0 has no chunks");
    assert_eq!(say("Status: nonsense\r\n\r\n").status, 500);
}

#[test]
fn a_program_s_end_says_what_became_of_it() {
    let bmc = Bmc::start(quick());
    for _ in 0..20 {
        let silent = bmc.get("/cgi/silent.cgi");
        assert_eq!((silent.status, silent.header("Content-Length")), (200, Some("0")), "always, not by a race");
    }
    assert_eq!(bmc.get("/cgi/killed.cgi").status, 500);
    let big = bmc.get("/cgi/big.cgi?5000000");
    assert_eq!(big.header("Content-Length"), Some("5000000"));
    assert!(big.body == pattern(5_000_000));
    assert_eq!(bmc.post("/cgi/deaf.cgi", &pattern(50_000)).text(), "no, thanks", "one that doesn't read its input");
    assert_eq!(bmc.get("/cgi/leaves.cgi").text(), "left open", "one whose child holds its output open");
    eventually("the child's last word, to an output that is still read", || bmc.folder.read("web/cgi/late.txt"));
    bmc.folder.write("web/cgi/not-one.cgi", "no program");
    assert_eq!(bmc.get("/cgi/not-one.cgi").status, 500, "a file that isn't executable");
}

#[test]
fn a_program_whose_client_goes_in_its_body_is_stopped_and_not_told_the_body_is_over() {
    let bmc = Bmc::start(quick());
    let mut connection = bmc.open();
    let head = "POST /cgi/hang.cgi?body HTTP/1.1\r\nHost: bmc\r\nContent-Length: 1000000\r\n\r\n";
    connection.send(&[head.as_bytes(), &pattern(100_000)].concat()).unwrap();
    let pid: i32 = eventually("the program's start", || bmc.folder.read("web/cgi/hang.pid")?.parse().ok());
    drop(connection);
    // SAFETY: signal 0 only asks whether the process is there.
    eventually("the program's end", || (unsafe { libc::kill(pid, 0) } != 0).then_some(()));
    assert_eq!(bmc.folder.read("web/cgi/hang.whole"), None);
}

#[test]
fn a_body_s_size_is_asked_for_and_100_continue_answered() {
    let bmc = Bmc::start(quick());
    let mut connection = bmc.open();
    let head = "POST /cgi/echo.cgi HTTP/1.1\r\nHost: bmc\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n";
    connection.send(head.as_bytes()).unwrap();
    assert_eq!(connection.head().unwrap().status, 100);
    connection.send(b"hello").unwrap();
    assert_eq!(connection.answer("POST").unwrap().text(), "hello");
    let chunked = bmc.ask("POST /cgi/echo.cgi HTTP/1.1\r\nHost: bmc\r\nTransfer-Encoding: chunked\r\n\r\n");
    assert_eq!((chunked.status, chunked.header("Connection")), (411, Some("close")));
}

#[test]
fn redfish_gets_mod_fastcgi_s_parameters_and_its_program_is_kept_alive() {
    let bmc = Bmc::start(quick());
    for folder in ["", "x/", "die/"] {
        std::fs::create_dir_all(bmc.folder.0.join("web/redfish/v1").join(folder)).unwrap();
        bmc.folder.write(&format!("web/redfish/v1/{folder}index.fcgi"), "");
    }
    let answer = bmc.get("/redfish/v1");
    assert_eq!((answer.status, answer.header("OData-Version"), answer.header("Status")), (200, Some("4.0"), None));
    let text = answer.text();
    let root = bmc.folder.0.display();
    for line in [
        "SCRIPT_NAME=/redfish/v1/index.fcgi".to_string(),
        format!("SCRIPT_FILENAME={root}/web/redfish/v1/index.fcgi"),
        "REQUEST_URI=/redfish/v1".to_string(),
        "REDIRECT_URI=/redfish/v1/".to_string(),
        "QUERY_STRING=".to_string(),
        "body=0".to_string(),
        format!("in {}", Path::new(&*STANDIN).parent().unwrap().display()),
    ] {
        assert!(text.lines().any(|had| had == line), "{line} isn't in {text}");
    }
    let pid = |text: &str| text.lines().find_map(|line| line.strip_prefix("pid=").map(String::from));
    let body = bmc.post("/redfish/v1/x", &pattern(200_000)).text();
    assert!(body.contains("body=200000\n") && body.contains("CONTENT_LENGTH=200000\n"), "{body}");
    assert_eq!(pid(&text), pid(&body), "one process for all");
    assert_eq!(bmc.get("/redfish/v1/die").status, 503);
    // It is started again, though not at once if it ended right after its start: that could go on for ever.
    let next =
        eventually("the program's second start", || Some(bmc.get("/redfish/v1/x")).filter(|next| next.status == 200));
    assert_ne!(pid(&next.text()), pid(&text));
    let said = bmc.get(&format!("/redfish/v1/x/?say{}", hexadecimal("Status: 401 No\r\nA: b\r\n\r\nsign in")));
    assert_eq!((said.status, said.header("A"), said.text().as_str()), (401, Some("b"), "sign in"));
}

/// A console server that says hello and then sends back what it gets, until that ends with "bye".
fn console() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                stream.write_all(b"RFB 055.008\n").unwrap();
                let mut piece = [0; 65536];
                while let Ok(count @ 1..) = stream.read(&mut piece) {
                    stream.write_all(&piece[..count]).unwrap();
                    if piece[..count].ends_with(b"bye") {
                        return;
                    }
                }
            });
        }
    });
    address
}

/// A client's frame, masked.
fn frame(kind: u8, text: &[u8]) -> Vec<u8> {
    let length = text.len() as u32;
    let mut bytes = vec![0x80 | kind, 0x80 | 127, 0, 0, 0, 0];
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&[9, 8, 7, 6]);
    bytes.extend(text.iter().enumerate().map(|(at, byte)| byte ^ [9, 8, 7, 6][at % 4]));
    bytes
}

/// The next frame from the server: its kind and its text.
fn next_frame(connection: &mut Connection) -> (u8, Vec<u8>) {
    let head = connection.exactly(2).unwrap();
    let length = match head[1] {
        126 => connection.exactly(2).unwrap().iter().fold(0, |length, byte| length << 8 | usize::from(*byte)),
        127 => connection.exactly(8).unwrap().iter().fold(0, |length, byte| length << 8 | usize::from(*byte)),
        length => usize::from(length),
    };
    (head[0], connection.exactly(length).unwrap())
}

const UPGRADE: &str = "GET /any?where HTTP/1.1\r\nHost: bmc\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
    Origin: https://bmc\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";

#[test]
fn the_console_is_reached_through_a_websocket() {
    let bmc = Bmc::with(quick(), console());
    let mut connection = bmc.open();
    connection.send(UPGRADE.as_bytes()).unwrap();
    let head = connection.head().unwrap();
    assert_eq!((head.status, head.header("Sec-WebSocket-Accept")), (101, Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")));
    assert_eq!(next_frame(&mut connection), (0x82, b"RFB 055.008\n".to_vec()));
    // More than the sockets on the way hold, in one frame: the echo comes back while the client still sends.
    let keys = pattern(2_000_000);
    let sent = frame(2, &keys);
    let (mut echoed, mut at) = (Vec::new(), 0);
    while echoed.len() < keys.len() {
        if at < sent.len() {
            let end = sent.len().min(at + 50_000);
            connection.send(&sent[at..end]).unwrap();
            at = end;
        }
        if at == sent.len() || echoed.len() + 200_000 < at {
            echoed.extend(next_frame(&mut connection).1);
        }
    }
    assert!(echoed == keys);
    connection.send(&frame(9, b"there?")).unwrap();
    assert_eq!(next_frame(&mut connection), (0x8a, b"there?".to_vec()));
    connection.send(&frame(2, b"bye")).unwrap();
    assert_eq!(next_frame(&mut connection), (0x82, b"bye".to_vec()));
    assert_eq!(next_frame(&mut connection), (0x88, Vec::new()), "the console's end");
    assert!(connection.rest().unwrap().is_empty());

    let mut connection = bmc.open();
    connection.send(UPGRADE.as_bytes()).unwrap();
    assert_eq!(connection.head().unwrap().status, 101);
    next_frame(&mut connection);
    connection.send(&frame(8, b"\x03\xe8")).unwrap();
    assert_eq!(next_frame(&mut connection), (0x88, b"\x03\xe8".to_vec()), "a goodbye is returned");
}

#[test]
fn a_websocket_that_can_t_be_is_refused() {
    let bmc = Bmc::start(quick());
    assert_eq!(bmc.ask(UPGRADE).status, 503, "nothing listens for the console");
    assert_eq!(bmc.ask(&UPGRADE.replace("Origin: https://bmc\r\n", "")).status, 400);
    assert_eq!(bmc.ask(&UPGRADE.replace("GET", "OPTIONS")).status, 404, "an ordinary request");
}

#[test]
fn plain_http_only_sends_on_to_https() {
    let bmc = Bmc::start(quick());
    bmc.folder.write("web/a.html", "a");
    let port = bmc.https.port();
    for (request, to) in [
        ("GET /a.html?b HTTP/1.1\r\nHost: bmc:80\r\n\r\n", format!("https://bmc:{port}/a.html?b")),
        ("GET /redfish/v1 HTTP/1.0\r\n\r\n", format!("https://127.0.0.1:{port}/redfish/v1")),
        (
            "POST /cgi/echo.cgi HTTP/1.1\r\nHost: [::1]\r\nContent-Length: 2\r\n\r\nab",
            format!("https://[::1]:{port}/cgi/echo.cgi"),
        ),
    ] {
        let answer = Connection::open(bmc.http, None).unwrap().ask(request).unwrap();
        assert_eq!((answer.status, answer.header("Location")), (301, Some(to.as_str())));
        assert_eq!((answer.header("Connection"), answer.body.as_slice()), (Some("close"), &b""[..]));
    }
}

#[test]
fn tls_1_2_is_refused() {
    let bmc = Bmc::start(quick());
    // The hello of a client that knows nothing newer: 32 bytes of its own, no session, one cipher, no compression, and one
    // extension, for how a key may sign. TLS 1.3 would be another.
    let signs = [0, 8, 0, 13, 0, 4, 0, 2, 8, 4];
    let hello = [&[0x16, 3, 1, 0, 55, 1, 0, 0, 51, 3, 3][..], &[7; 32], &[0, 0, 2, 0xC0, 0x2F, 1, 0], &signs].concat();
    let mut old = Connection::open(bmc.https, None).unwrap();
    old.send(&hello).unwrap();
    // An alert, and a fatal one: protocol_version, 70.
    assert_eq!(old.rest().unwrap(), [0x15, 3, 3, 0, 2, 2, 70]);
    bmc.folder.write("web/a.html", "a");
    assert_eq!(bmc.get("/a.html").status, 200);
}

#[test]
fn a_request_that_isn_t_one_is_refused_and_a_slow_one_dropped() {
    let bmc = Bmc::start(Limits { head_within: Duration::from_secs(2), idle: Duration::from_secs(2), ..quick() });
    let long = format!("GET /{} HTTP/1.1\r\nHost: bmc\r\n\r\n", "a".repeat(20_000));
    assert_eq!(bmc.ask(&long).status, 414);
    assert_eq!(bmc.ask("BREW / HTTP/1.1\r\nHost: bmc\r\n\r\n").status, 501);
    for begun in ["", "GET / HT"] {
        let mut slow = bmc.open();
        slow.send(begun.as_bytes()).unwrap();
        assert!(slow.rest().unwrap().is_empty(), "{begun:?}");
    }
}

#[test]
fn one_address_can_t_take_every_connection_and_the_idlest_gives_way() {
    let bmc = Bmc::start(Limits { connections: 4, per_address: 3, idle: Duration::from_secs(600), ..quick() });
    bmc.folder.write("web/a.html", "a");
    let ask = "GET /a.html HTTP/1.1\r\nHost: bmc\r\n\r\n";
    let mut open: Vec<Connection> = (0..3).map(|_| bmc.open()).collect();
    for connection in &mut open {
        assert_eq!(connection.ask(ask).unwrap().status, 200);
    }
    assert_eq!(bmc.get("/a.html").status, 200, "the fourth takes the place of the one idle longest");
    assert!(open[0].ask(ask).is_err(), "which is closed");
    assert_eq!(open[2].ask(ask).unwrap().status, 200, "and no other");
}

#[test]
fn thousands_of_connections_leave_nothing_behind() {
    let bmc = Bmc::start(quick());
    bmc.folder.write("web/a.html", "a");
    let files = || std::fs::read_dir("/dev/fd").unwrap().count();
    let before = files();
    for number in 0..300 {
        match number % 3 {
            0 => assert_eq!(bmc.get("/a.html").status, 200),
            1 => drop(bmc.open()),
            _ => drop(std::net::TcpStream::connect(bmc.https).unwrap()),
        }
    }
    // Other tests of this process have files open too, so the count only has to come back to about what it was.
    eventually("the connections' end", || (files() < before + 100).then_some(()));
}

/// The program itself, as the script starts it.
struct Installed {
    folder: Folder,
    https: SocketAddr,
}

impl Installed {
    fn new() -> Installed {
        let folder = Folder::new();
        // Its name is what `killall` goes by, here one of its own.
        std::fs::copy(&*SERVER, folder.0.join("server")).unwrap();
        let free = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (https, http) = (free(), free());
        let path = folder.0.display().to_string();
        let config = include_str!("fixtures/lighttpd.conf")
            .replace("\"/web/\"", &format!("\"{path}/web/\""))
            .replace("/tmp/httpd/lighttpd_error.log", &format!("{path}/error.log"))
            .replace("/tmp/fcgi.socket", &format!("{path}/fcgi.socket"))
            .replace("/bin/index.fcgi", &STANDIN)
            .replace("/nv/lighttpd_port.conf", &format!("{path}/ports.conf"));
        let socket =
            format!("$SERVER[\"socket\"] == \"{https}\" {{\nssl.engine = \"enable\"\nssl.pemfile = \"{PEM}\"\n}}\n");
        folder.write("lighttpd.conf", config);
        folder.write("ports.conf", format!("server.port = {}\n{socket}", http.port()));
        folder.write("web/a.html", "a");
        Installed { folder, https }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(self.folder.0.join("server"));
        command.args(args).arg("-f").arg(self.folder.0.join("lighttpd.conf")).current_dir(&self.folder.0);
        command.output().unwrap()
    }

    fn answers(&self) -> bool {
        let ask =
            || Connection::open(self.https, Some(&common::tls()))?.ask("GET /a.html HTTP/1.1\r\nHost: bmc\r\n\r\n");
        ask().is_ok_and(|answer| answer.status == 200)
    }

    /// The last pair of processes the log names: the server and its keeper.
    fn pids(&self) -> Option<(i32, i32)> {
        let log = self.folder.read("error.log")?;
        let line = log.lines().rfind(|line| line.contains(" serves, kept by "))?;
        let mut numbers = line.split(|letter: char| !letter.is_ascii_digit()).filter(|part| !part.is_empty()).rev();
        let keeper = numbers.next()?.parse().ok()?;
        Some((numbers.next()?.parse().ok()?, keeper))
    }

    fn kill(&self, pid: i32) {
        // SAFETY: kill touches no memory, and the process is one this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    }
}

#[test]
fn the_script_s_check_finds_ok_only_in_a_sound_configuration() {
    let installed = Installed::new();
    let said = |output: &std::process::Output| {
        String::from_utf8_lossy(&[output.stdout.as_slice(), output.stderr.as_slice()].concat()).into_owned()
    };
    let sound = installed.run(&["-t"]);
    assert!(sound.status.success() && said(&sound).contains("OK"), "{}", said(&sound));
    installed.folder.write("ports.conf", "server.port = OK\n");
    let broken = installed.run(&["-t"]);
    assert!(
        !broken.status.success() && !said(&broken).contains("OK") && !said(&broken).is_empty(),
        "{}",
        said(&broken)
    );
}

#[test]
fn a_server_that_dies_is_started_again_and_killall_ends_it_for_good() {
    let installed = Installed::new();
    let started = installed.run(&["-m", "lib/"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    assert!(installed.answers(), "it listens before it returns to the script");
    let (server, keeper) = eventually("the log's line", || installed.pids());
    installed.kill(server);
    let (next, same) = eventually("the server's next start", || installed.pids().filter(|(pid, _)| *pid != server));
    assert_eq!(same, keeper);
    eventually("an answer", || installed.answers().then_some(()));
    // As `killall -9 lighttpd`, whichever it comes to first, and a start right after.
    installed.kill(next);
    installed.kill(keeper);
    let started = installed.run(&["-m", "lib/"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    assert!(installed.answers());
    let (server, last) = eventually("the last pair", || installed.pids().filter(|(_, pid)| *pid != keeper));
    installed.kill(last);
    // Without its keeper it ends by itself: at once on Linux, within a second or two elsewhere.
    eventually("the server's end", || (!installed.answers()).then_some(()));
    // SAFETY: as above, and signal 0 only asks.
    eventually("the process's end", || (unsafe { libc::kill(server, 0) } != 0).then_some(()));
    // Its FastCGI program outlives it, as on the BMC. This ends the last one here.
    let socket = std::os::unix::net::UnixStream::connect(installed.folder.0.join("fcgi.socket-0"));
    if let Ok(mut socket) = socket {
        let mut request = Vec::new();
        let variables = vec![(b"REQUEST_URI".to_vec(), b"/redfish/v1/die".to_vec())];
        bmc_web::fastcgi::record(&mut request, 4, &bmc_web::fastcgi::parameters(&variables));
        bmc_web::fastcgi::record(&mut request, 5, b"");
        match socket.write_all(&request) {
            Err(error) if error.kind() != ErrorKind::BrokenPipe => panic!("{error}"),
            _ => {}
        }
    }
}
