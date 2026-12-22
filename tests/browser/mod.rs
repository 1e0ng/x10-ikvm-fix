//! The iKVM page in a real browser, for tests/phone.rs: a stand-in for the BMC's web server on 127.0.0.1, which serves
//! the files it is given, and Chrome, without a window, driven through its DevTools protocol, as a phone (its size, its
//! scale, a finger for its pointer) or as a desktop. Nothing here reaches a BMC, or the internet.
//!
//! The browser is the program CHROME_BIN names, or the first of [`NAMES`] there is. With none, the tests fail and say
//! what to install; they never pass without one.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use x10_ikvm_fix::live::REDIRECT;

/// What a Chrome, or a Chromium, is called on the PATH, and where macOS keeps it, in the order they are looked for.
/// GitHub's ubuntu-latest has google-chrome.
pub const NAMES: [&str; 6] = [
    "chrome-headless-shell",
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
];

/// How long a page has to come to what a test waits for.
const PATIENCE: Duration = Duration::from_secs(30);

/// Files served as the BMC serves them, by their path, whatever the query; the iKVM page at [`REDIRECT`].
pub struct Site {
    port: u16,
}

impl Site {
    pub fn serve(files: BTreeMap<String, Vec<u8>>) -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let files = Arc::new(files);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = Arc::clone(&files);
                // A browser that goes away mid-answer is no failure of the test's.
                std::thread::spawn(move || answer(stream, &files).ok());
            }
        });
        Site { port }
    }

    /// The iKVM page, as its launcher opens it.
    pub fn page(&self) -> String {
        format!("http://127.0.0.1:{}{REDIRECT}?url_name=man_ikvm_html5_bootstrap", self.port)
    }
}

/// One request on `stream`, answered from `files`: 404 for a path not there.
fn answer(mut stream: TcpStream, files: &BTreeMap<String, Vec<u8>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let header = line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        if let Some((_, value)) = header {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    std::io::copy(&mut reader.take(length), &mut std::io::sink())?;
    let target = request.split(' ').nth(1).unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/");
    let kind = match path.rsplit('.').next() {
        Some("cgi") => "text/html",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    let (status, body) = files.get(path).map_or(("404 Not Found", &[][..]), |body| ("200 OK", body.as_slice()));
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

/// What a page is looked at with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// An iPhone's Safari: a finger for its pointer, three pixels to each of the page's.
    Phone,
    /// A desktop's Chrome: a mouse, one pixel to each of the page's.
    Desktop,
    /// The same, but a Mac's Safari, by what it says it is.
    DesktopSafari,
}

impl Device {
    /// What it says it is, and on what: 3.90's scripts treat Chrome apart from the rest, by that alone.
    fn says(self) -> Option<(&'static str, &'static str)> {
        match self {
            Device::Phone => Some((
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Mobile/15E148 Safari/604.1",
                "iPhone",
            )),
            Device::Desktop => None,
            Device::DesktopSafari => Some((
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15",
                "MacIntel",
            )),
        }
    }
}

/// The browser, stopped as it is dropped.
pub struct Chrome {
    child: Child,
    port: u16,
    _profile: tempfile::TempDir,
}

impl Chrome {
    pub fn start() -> Chrome {
        Chrome::start_one_of(&candidates(std::env::var_os("CHROME_BIN"))).unwrap_or_else(|why| panic!("{why}"))
    }

    /// The first of `programs` there is, started: what is wrong, and what to do, if there is none, or it doesn't start.
    pub fn start_one_of(programs: &[OsString]) -> Result<Chrome, String> {
        let profile = tempfile::tempdir().map_err(|error| format!("a folder for the browser's profile: {error}"))?;
        for program in programs {
            let mut command = Command::new(program);
            command
                .args(["--headless", "--remote-debugging-port=0", "--hide-scrollbars", "--no-first-run"])
                .arg(format!("--user-data-dir={}", profile.path().display()))
                // A whole Chrome's own business, none of it a test's: its updates, and a Mac's keychain.
                .args(["--no-default-browser-check", "--disable-background-networking", "--disable-component-update"])
                .args(["--password-store=basic", "--use-mock-keychain"]);
            // The pages are the test's own, and a Linux container or a locked-down kernel often gives Chrome nothing to
            // build its sandbox with, without which it wouldn't start.
            if cfg!(target_os = "linux") {
                command.arg("--no-sandbox");
            }
            match command.arg("about:blank").stdout(Stdio::null()).stderr(Stdio::piped()).spawn() {
                Ok(child) => return Chrome::listening(child, profile, program),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", program.display())),
            }
        }
        let tried: Vec<String> = programs.iter().map(|program| program.display().to_string()).collect();
        Err(format!(
            "these tests run the iKVM page in a real browser, and there is none: tried {}. Install Google Chrome or Chromium, or name the one to use in CHROME_BIN",
            tried.join(", ")
        ))
    }

    /// The browser just started, once it says where its DevTools listen, "DevTools listening on
    /// ws://127.0.0.1:50123/devtools/browser/…"; then the rest it says is read to its end, so that it never waits for a
    /// reader.
    fn listening(mut child: Child, profile: tempfile::TempDir, program: &OsString) -> Result<Chrome, String> {
        let mut lines = BufReader::new(child.stderr.take().expect("its stderr is piped")).lines();
        let mut chrome = Chrome { child, port: 0, _profile: profile };
        let mut said = Vec::new();
        for line in lines.by_ref().map_while(Result::ok) {
            let port = line.split_once("ws://127.0.0.1:").and_then(|(_, rest)| rest.split('/').next()?.parse().ok());
            if let Some(port) = port {
                chrome.port = port;
                std::thread::spawn(move || lines.map_while(Result::ok).for_each(drop));
                return Ok(chrome);
            }
            said.push(line);
        }
        Err(format!("{} ended before its DevTools listened, saying:\n{}", program.display(), said.join("\n")))
    }

    /// A tab of its own as `device`, `width` by `height`, with `url` open in it.
    pub fn open(&self, url: &str, device: Device, width: u32, height: u32) -> Tab {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(stream, "PUT /json/new?about:blank HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", self.port).unwrap();
        // It keeps the connection open: its answer ends where its JSON does.
        let mut answer = BufReader::new(stream);
        while answer.by_ref().lines().next().unwrap().unwrap() != "" {}
        let target = serde_json::Deserializer::from_reader(answer).into_iter::<Value>().next().unwrap().unwrap();
        let mut tab = Tab::attach(target["webSocketDebuggerUrl"].as_str().unwrap(), device);
        tab.size(width, height);
        if device == Device::Phone {
            tab.call("Emulation.setTouchEmulationEnabled", json!({"enabled": true, "maxTouchPoints": 5}));
        }
        if let Some((agent, platform)) = device.says() {
            tab.call("Emulation.setUserAgentOverride", json!({"userAgent": agent, "platform": platform}));
        }
        tab.call("Page.navigate", json!({"url": url}));
        tab
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The programs to look for: `chosen`, CHROME_BIN's, alone, or without one each of [`NAMES`].
pub fn candidates(chosen: Option<OsString>) -> Vec<OsString> {
    chosen.map_or_else(|| NAMES.map(OsString::from).to_vec(), |chosen| vec![chosen])
}

/// A tab, spoken to over the DevTools protocol's WebSocket (RFC 6455).
pub struct Tab {
    stream: TcpStream,
    device: Device,
    asked: u64,
}

impl Tab {
    fn attach(url: &str, device: Device) -> Tab {
        let (host, path) = url.trim_start_matches("ws://").split_once('/').unwrap();
        let mut stream = TcpStream::connect(host).unwrap();
        write!(
            stream,
            "GET /{path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: aWt2bS1vbi1hLXBob25lIQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&head));
        // A browser that never answers fails the test, rather than hold it for good.
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        Tab { stream, device, asked: 0 }
    }

    /// `method` called with `params`, and its result; the events that come meanwhile passed over.
    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.asked += 1;
        let text = json!({"id": self.asked, "method": method, "params": params}).to_string();
        // One frame of text, masked with zeros, which leave it as it is.
        let mut frame = vec![0x81, 0x80 | 127];
        frame.extend_from_slice(&(text.len() as u64).to_be_bytes());
        frame.extend_from_slice(&[0; 4]);
        frame.extend_from_slice(text.as_bytes());
        self.stream.write_all(&frame).unwrap();
        loop {
            let mut said = self.message().unwrap_or_else(|error| panic!("{method}: {error}"));
            if said["id"] == self.asked {
                assert!(said.get("error").is_none(), "{method}: {said}");
                return said["result"].take();
            }
        }
    }

    /// The next message, its frames joined.
    fn message(&mut self) -> std::io::Result<Value> {
        let mut whole = Vec::new();
        loop {
            let mut head = [0; 2];
            self.stream.read_exact(&mut head)?;
            let mut long = [0; 8];
            let more = match head[1] & 0x7f {
                126 => 2,
                127 => 8,
                _ => 0,
            };
            self.stream.read_exact(&mut long[8 - more..])?;
            let length = if more == 0 { u64::from(head[1] & 0x7f) } else { u64::from_be_bytes(long) };
            let start = whole.len();
            whole.resize(start + length as usize, 0);
            self.stream.read_exact(&mut whole[start..])?;
            if head[0] & 0x80 != 0 {
                return Ok(serde_json::from_slice(&whole)?);
            }
        }
    }

    /// The window made `width` by `height`, as a rotation, or the browser's bars coming or going, makes it.
    pub fn size(&mut self, width: u32, height: u32) {
        let phone = self.device == Device::Phone;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": if phone { 3 } else { 1 }, "mobile": phone}),
        );
    }

    /// What `script`, an expression, gives; an error of its own fails the test.
    pub fn eval(&mut self, script: &str) -> Value {
        let mut said = self.call("Runtime.evaluate", json!({"expression": script, "returnByValue": true}));
        assert!(said.get("exceptionDetails").is_none(), "{script}: {said}");
        said["result"]["value"].take()
    }

    /// Waits until `script` is true, asked again for as long as [`PATIENCE`], an error of its own not true yet.
    pub fn until(&mut self, script: &str) {
        let since = Instant::now();
        let asked = format!("(function () {{ try {{ return !!({script}); }} catch (e) {{ return false; }} }})()");
        while self.eval(&asked) != true {
            if since.elapsed() > PATIENCE {
                let errors = self.eval("window.console_ && console_.errors");
                panic!("never so: {script}; the page's own errors: {errors}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Two frames drawn, so that a change of the window's size, or of the page, is laid out.
    pub fn settle(&mut self) {
        self.eval(
            "window.settled = false; requestAnimationFrame(function () { requestAnimationFrame(function () { window.settled = true; }); })",
        );
        self.until("window.settled");
    }

    /// A finger put down at the first of `points`, of the window's, moved through the rest and lifted: a tap for one.
    pub fn touch(&mut self, points: &[(f64, f64)]) {
        for (at, (x, y)) in points.iter().enumerate() {
            let kind = if at == 0 { "touchStart" } else { "touchMove" };
            self.call("Input.dispatchTouchEvent", json!({"type": kind, "touchPoints": [{"x": x, "y": y}]}));
        }
        self.call("Input.dispatchTouchEvent", json!({"type": "touchEnd", "touchPoints": []}));
    }

    /// The mouse moved to `x`, `y`, its left button pressed there and let go, and its wheel turned.
    pub fn mouse(&mut self, x: f64, y: f64) {
        for (kind, button) in [("mouseMoved", "none"), ("mousePressed", "left"), ("mouseReleased", "left")] {
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type": kind, "x": x, "y": y, "button": button, "clickCount": 1}),
            );
        }
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": 120}),
        );
    }

    /// The window as it is on the screen, a PNG.
    pub fn shot(&mut self) -> Vec<u8> {
        let shot = self.call("Page.captureScreenshot", json!({"format": "png"}));
        base64::engine::general_purpose::STANDARD.decode(shot["data"].as_str().unwrap()).unwrap()
    }
}
