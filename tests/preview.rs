//! `preview` (src/preview.rs): the headers as the BMC and the browser each get them through a proxy on plain HTTP,
//! the cookies, the log's lines and `--for`; the whole proxy against a stand-in for the BMC, the patch's script and
//! page served, a WebSocket passed through, and its deadline; and, by hand only, against a real BMC running stock 3.90
//! (`the_real_bmc_through_the_preview`).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use base64::Engine as _;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use x10_ikvm_fix::bmc::encode_uri_component;
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::live::{Kind, Prepared, prepare};
use x10_ikvm_fix::patch::{X10_390, load};
use x10_ikvm_fix::preview::{
    LONGEST, Log, Upstream, answer_head, browser_case, for_plain_http, handshake, is_websocket, logged, parse_for,
    proxy_origin, rebased, serve, to_bmc, to_browser,
};
use x10_ikvm_fix::time::{clock, js_date, now};
use x10_ikvm_fix::tls::Trust;
use x10_ikvm_fix::{served, sha256, testing};

const PROXY: &str = "http://127.0.0.1:8080";
const BMC: &str = "https://bmc.example.com";

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.append(HeaderName::from_bytes(name.as_bytes()).unwrap(), HeaderValue::from_str(value).unwrap());
    }
    map
}

/// `map` by name, each name's values in order.
fn by_name(map: &HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut named: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in map {
        named.entry(name.as_str().to_string()).or_default().push(value.to_str().unwrap().to_string());
    }
    named
}

fn expected(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    pairs
        .iter()
        .map(|(name, values)| (name.to_string(), values.iter().map(|value| value.to_string()).collect()))
        .collect()
}

#[test]
fn the_browsers_request_reaches_the_bmc_as_its_own_pages_would_send_it() {
    let browser = headers(&[
        ("host", "127.0.0.1:8080"),
        ("connection", "keep-alive, x-private"),
        ("keep-alive", "timeout=5"),
        ("x-private", "of this connection"),
        ("te", "trailers"),
        ("content-length", "27"),
        ("content-type", "application/x-www-form-urlencoded"),
        ("origin", PROXY),
        ("referer", "http://127.0.0.1:8080/cgi/url_redirect.cgi?url_name=man_ikvm_html5"),
        ("cookie", "SID=a-session; langSetFlag=0"),
        ("csrf_token", "a-csrf-token"),
        ("accept-encoding", "gzip, deflate"),
        ("if-none-match", "\"1-2-3\""),
        ("if-modified-since", "Mon, 14 Dec 2026 01:43:00 GMT"),
        ("range", "bytes=0-99"),
    ]);
    let kept: &[(&str, &[&str])] = &[
        ("content-type", &["application/x-www-form-urlencoded"]),
        ("origin", &[BMC]),
        ("referer", &["https://bmc.example.com/cgi/url_redirect.cgi?url_name=man_ikvm_html5"]),
        ("cookie", &["SID=a-session; langSetFlag=0"]),
        ("csrf_token", &["a-csrf-token"]),
    ];
    let whole: &[(&str, &[&str])] = &[
        ("accept-encoding", &["gzip, deflate"]),
        ("if-none-match", &["\"1-2-3\""]),
        ("if-modified-since", &["Mon, 14 Dec 2026 01:43:00 GMT"]),
        ("range", &["bytes=0-99"]),
    ];
    assert_eq!(by_name(&to_bmc(&browser, PROXY, BMC, false).unwrap()), expected(&[kept, whole].concat()));
    assert_eq!(
        by_name(&to_bmc(&browser, PROXY, BMC, true).unwrap()),
        expected(kept),
        "a file to be checked, asked for whole and unzipped"
    );

    let elsewhere = headers(&[
        ("host", "127.0.0.1:8080"),
        ("origin", "http://127.0.0.1:80800"),
        ("referer", "https://example.com/"),
    ]);
    assert_eq!(
        by_name(&to_bmc(&elsewhere, PROXY, BMC, false).unwrap()),
        expected(&[("origin", &["http://127.0.0.1:80800"]), ("referer", &["https://example.com/"])]),
        "another origin's, as it came"
    );

    let mut garbled = headers(&[("host", "127.0.0.1:8080")]);
    garbled.insert("referer", HeaderValue::from_bytes(b"http://127.0.0.1:8080/\xff").unwrap());
    assert_eq!(format!("{:#}", to_bmc(&garbled, PROXY, BMC, false).unwrap_err()), "its referer isn't text");
}

#[test]
fn a_websocket_upgrade_keeps_its_own_connection_headers() {
    let browser = headers(&[
        ("host", "127.0.0.1:8080"),
        ("connection", "keep-alive, Upgrade"),
        ("upgrade", "websocket"),
        ("keep-alive", "timeout=5"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ("sec-websocket-version", "13"),
        ("sec-websocket-protocol", "binary"),
        ("origin", PROXY),
        ("cookie", "SID=a-session"),
    ]);
    assert!(is_websocket(&browser));
    assert_eq!(
        by_name(&to_bmc(&browser, PROXY, BMC, false).unwrap()),
        expected(&[
            ("connection", &["Upgrade"]),
            ("upgrade", &["websocket"]),
            ("sec-websocket-key", &["dGhlIHNhbXBsZSBub25jZQ=="]),
            ("sec-websocket-version", &["13"]),
            ("sec-websocket-protocol", &["binary"]),
            ("origin", &[BMC]),
            ("cookie", &["SID=a-session"]),
        ])
    );
    assert!(!is_websocket(&headers(&[("upgrade", "websocket")])), "no Connection: Upgrade");
    assert!(!is_websocket(&headers(&[("upgrade", "h2c"), ("connection", "Upgrade")])));
    assert!(is_websocket(&headers(&[("upgrade", "WebSocket"), ("connection", "upgrade")])));

    let switching = headers(&[
        ("connection", "Upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        ("sec-websocket-protocol", "binary"),
        ("strict-transport-security", "max-age=31536000; includeSubdomains"),
    ]);
    assert_eq!(
        by_name(&to_browser(&switching, PROXY, BMC, true, false).unwrap()),
        expected(&[
            ("connection", &["Upgrade"]),
            ("upgrade", &["websocket"]),
            ("sec-websocket-accept", &["s3pPLMBiTxaQ9kYGzzhZRbK+xOo="]),
            ("sec-websocket-protocol", &["binary"]),
        ])
    );
}

#[test]
fn a_websockets_handshake_reaches_the_bmc_as_a_browser_writes_it() {
    for (name, cased) in [
        ("sec-websocket-key", "Sec-WebSocket-Key"),
        ("sec-websocket-version", "Sec-WebSocket-Version"),
        ("sec-websocket-protocol", "Sec-WebSocket-Protocol"),
        ("sec-websocket-extensions", "Sec-WebSocket-Extensions"),
        ("user-agent", "User-Agent"),
        ("accept-encoding", "Accept-Encoding"),
        ("cookie", "Cookie"),
        ("connection", "Connection"),
        ("csrf_token", "Csrf_token"),
    ] {
        assert_eq!(browser_case(name), cased);
    }
    let browser = headers(&[
        ("host", "127.0.0.1:8080"),
        ("connection", "Upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ("origin", PROXY),
        ("cookie", "SID=a-session"),
    ]);
    let sent =
        String::from_utf8(handshake("/", "bmc.example.com", &to_bmc(&browser, PROXY, BMC, false).unwrap())).unwrap();
    let lines: Vec<&str> = sent.split("\r\n").collect();
    assert_eq!(lines[..2], ["GET / HTTP/1.1", "Host: bmc.example.com"], "{sent}");
    assert_eq!(lines[lines.len() - 2..], ["", ""], "a blank line ends it: {sent}");
    let mut named = lines[2..lines.len() - 2].to_vec();
    named.sort_unstable();
    assert_eq!(
        named,
        [
            "Connection: Upgrade",
            "Cookie: SID=a-session",
            "Origin: https://bmc.example.com",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "Upgrade: websocket"
        ]
    );
}

#[test]
fn the_bmcs_answer_to_a_handshake_is_read_up_to_its_blank_line() {
    let (status, answered) =
        answer_head(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n")
            .unwrap();
    assert_eq!(status, StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        by_name(&answered),
        expected(&[
            ("upgrade", &["websocket"]),
            ("connection", &["Upgrade"]),
            ("sec-websocket-accept", &["s3pPLMBiTxaQ9kYGzzhZRbK+xOo="])
        ])
    );
    let (status, answered) = answer_head(b"HTTP/1.0 200 OK\r\nContent-Type:text/html\r\n\r\n").unwrap();
    assert_eq!((status, answered["content-type"].to_str().unwrap()), (StatusCode::OK, "text/html"));
    for (head, said) in [
        (&b"RFB 003.008\n"[..], "the BMC's answer starts \"RFB 003.008\", no HTTP status line"),
        (b"HTTP/1.1 abc Nope\r\n\r\n", "the BMC's answer starts \"HTTP/1.1 abc Nope\", no HTTP status line"),
        (
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade websocket\r\n\r\n",
            "the BMC's answer has a header line with no colon",
        ),
    ] {
        assert_eq!(format!("{:#}", answer_head(head).unwrap_err()), said);
    }
}

#[test]
fn the_bmcs_answer_reaches_the_browser_as_plain_http_keeps_it() {
    let bmc = headers(&[
        ("connection", "close"),
        ("transfer-encoding", "chunked"),
        ("content-length", "25401"),
        ("strict-transport-security", "max-age=31536000; includeSubdomains"),
        ("x-frame-options", "SAMEORIGIN"),
        ("location", "https://bmc.example.com/cgi/url_redirect.cgi?url_name=mainmenu"),
        ("set-cookie", "SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT"),
        ("set-cookie", "SID=a-session; path=/; secure; HttpOnly"),
        ("content-type", "application/javascript"),
        ("etag", "\"1-2-3\""),
        ("last-modified", "Fri, 17 Jul 2020 00:00:00 GMT"),
    ]);
    let common: &[(&str, &[&str])] = &[
        ("x-frame-options", &["SAMEORIGIN"]),
        ("location", &["http://127.0.0.1:8080/cgi/url_redirect.cgi?url_name=mainmenu"]),
        ("set-cookie", &["SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT", "SID=a-session; path=/; HttpOnly"]),
        ("content-type", &["application/javascript"]),
    ];
    let of_its_bytes: &[(&str, &[&str])] =
        &[("etag", &["\"1-2-3\""]), ("last-modified", &["Fri, 17 Jul 2020 00:00:00 GMT"])];
    let no_store: &[(&str, &[&str])] = &[("cache-control", &["no-store"])];
    assert_eq!(
        by_name(&to_browser(&bmc, PROXY, BMC, false, false).unwrap()),
        expected(&[common, of_its_bytes].concat())
    );
    assert_eq!(
        by_name(&to_browser(&bmc, PROXY, BMC, false, true).unwrap()),
        expected(&[common, no_store].concat()),
        "a file the patch replaced"
    );

    for (location, said) in [
        ("https://bmc.example.com:443/cgi/logout.cgi", "http://127.0.0.1:8080/cgi/logout.cgi"),
        ("https://bmc.example.com", "http://127.0.0.1:8080"),
        ("/cgi/url_redirect.cgi?url_name=mainmenu", "/cgi/url_redirect.cgi?url_name=mainmenu"),
        ("https://bmc.example.com.example.com/", "https://bmc.example.com.example.com/"),
        ("https://www.supermicro.com/", "https://www.supermicro.com/"),
    ] {
        let out = to_browser(&headers(&[("location", location)]), PROXY, BMC, false, false).unwrap();
        assert_eq!(out["location"], said, "{location}");
    }
    assert_eq!(rebased("https://bmc.example.com?x=1", BMC, PROXY).as_deref(), Some("http://127.0.0.1:8080?x=1"));
    assert_eq!(rebased("https://bmc.example.comx/", BMC, PROXY), None);
}

#[test]
fn a_cookie_from_plain_http_loses_what_wants_https_alone() {
    for (cookie, kept) in [
        ("SID=a-session; path=/; secure; HttpOnly", "SID=a-session; path=/; HttpOnly"),
        ("SID=a-session;Secure", "SID=a-session"),
        ("SID=a-session; Domain=bmc.example.com; Path=/", "SID=a-session; Path=/"),
        ("SID=a-session; SameSite=None; Secure", "SID=a-session"),
        ("SID=a-session; SameSite=Lax", "SID=a-session; SameSite=Lax"),
        ("SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT", "SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT"),
        ("secure=1; path=/", "secure=1; path=/"),
        ("langSetFlag=0", "langSetFlag=0"),
    ] {
        assert_eq!(for_plain_http(cookie), kept, "{cookie}");
    }
}

#[test]
fn for_takes_a_whole_number_and_its_unit_up_to_8_hours() {
    for (text, seconds) in [("8h", 28_800), ("90m", 5_400), ("45s", 45), ("1h", 3_600), ("480m", 28_800)] {
        assert_eq!(parse_for(text).unwrap(), Duration::from_secs(seconds), "{text}");
    }
    assert_eq!(LONGEST, Duration::from_secs(28_800));
    for (text, said) in [
        ("9h", "--for \"9h\": more than none, and 8 hours at most"),
        ("481m", "--for \"481m\": more than none, and 8 hours at most"),
        ("0m", "--for \"0m\": more than none, and 8 hours at most"),
        ("2d", "--for \"2d\": its unit is s, m or h"),
        ("1.5h", "--for \"1.5h\": its unit is s, m or h"),
        ("2", "--for \"2\": a whole number and its unit, 45s, 90m or 2h"),
        ("h", "--for \"h\": a whole number and its unit, 45s, 90m or 2h"),
        ("-1h", "--for \"-1h\": a whole number and its unit, 45s, 90m or 2h"),
        ("", "--for \"\": a whole number and its unit, 45s, 90m or 2h"),
        ("99999999999999999999h", "--for \"99999999999999999999h\": number too large to fit in target type"),
    ] {
        assert_eq!(format!("{:#}", parse_for(text).unwrap_err()), said, "{text}");
    }
}

#[test]
fn the_log_names_a_request_by_its_path_and_its_page_alone() {
    assert_eq!(
        logged(&Method::GET, "/cgi/url_redirect.cgi", Some("url_name=man_ikvm_html5_bootstrap")),
        "GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap"
    );
    assert_eq!(
        logged(&Method::GET, "/cgi/logout.cgi", Some("time_stamp=Mon%20Dec%2014%202026")),
        "GET /cgi/logout.cgi?…"
    );
    assert_eq!(
        logged(&Method::GET, "/cgi/url_redirect.cgi", Some("url_name=x%22y&SID=a-session")),
        "GET /cgi/url_redirect.cgi?…"
    );
    assert_eq!(logged(&Method::POST, "/cgi/login.cgi", None), "POST /cgi/login.cgi");
    assert_eq!(logged(&Method::GET, "/", Some("")), "GET /");
    assert_eq!(clock(1_796_799_845), "07:04:05", "9 Dec 2026, in UTC");

    assert_eq!(proxy_origin(&headers(&[("host", "127.0.0.1:8080")])).unwrap(), PROXY);
    assert_eq!(format!("{:#}", proxy_origin(&HeaderMap::new()).unwrap_err()), "the request has no Host");
    assert_eq!(
        format!("{:#}", proxy_origin(&headers(&[("host", "a.example/path")])).unwrap_err()),
        "the request's Host \"a.example/path\" isn't a host and port"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// The whole proxy, against a stand-in.

/// What the preview serves in place of the stand-in's files, made from the synthetic image as `build` makes it: its
/// keyboard script with the real key table added, and its iKVM page without its container (src/testing.rs).
fn prepared() -> Vec<Prepared> {
    let bin = testing::web_image();
    let firmware = testing::firmware(&bin, &testing::zip("TEST.bin", &bin));
    prepare(&Image::parse(&bin).unwrap(), &firmware).unwrap()
}

/// `template` as the BMC's CGI serves it: each `$(TAG)` filled in, the session's value for `$(SID)`, and its CSRF
/// script before `</body>`.
fn as_served(template: &str) -> String {
    let mut page = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("$(") {
        let end = start + rest[start..].find(')').unwrap();
        page.push_str(&rest[..start]);
        page.push_str(if &rest[start + 2..end] == "SID" { "c2Vzc2lvbi12YWx1ZQ==" } else { "dropdown" });
        rest = &rest[end + 1..];
    }
    page.push_str(rest);
    page.replace("</body>", "<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"a-csrf-token\");</script></body>")
}

/// The stand-in for the BMC, plain HTTP on 127.0.0.1: its address, and each request it was sent, its method and path,
/// its headers and its body.
struct StandIn {
    origin: String,
    seen: Mutex<Vec<(String, HeaderMap, Bytes)>>,
}

impl StandIn {
    fn seen(&self, request: &str) -> HeaderMap {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .find(|(said, _, _)| said == request)
            .map(|(_, headers, _)| headers.clone())
            .unwrap_or_else(|| panic!("{request} never reached the BMC"))
    }
}

async fn stand_in() -> Arc<StandIn> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bmc = Arc::new(StandIn {
        origin: format!("http://{}", listener.local_addr().unwrap()),
        seen: Mutex::new(Vec::new()),
    });
    let app = Router::new().fallback(as_the_bmc).with_state(bmc.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    bmc
}

fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut answer = Response::builder().status(status);
    for (name, value) in headers {
        answer = answer.header(*name, *value);
    }
    answer.body(body.into()).unwrap()
}

/// The BMC as the stand-in answers: the synthetic image's keyboard script and iKVM page, as 3.90's are to the synthetic
/// firmware, a script the patch leaves, the login, which sets a Secure cookie and sends the browser on to its own
/// address, and a WebSocket at `/` that echoes what it is sent.
async fn as_the_bmc(State(bmc): State<Arc<StandIn>>, mut request: axum::extract::Request) -> Response {
    let said = format!("{} {}", request.method(), request.uri().path());
    let query = request.uri().query().unwrap_or_default().to_string();
    let headers = request.headers().clone();
    if headers.contains_key("upgrade") {
        bmc.seen.lock().unwrap().push((said, headers, Bytes::new()));
        let upgrade = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            let mut socket = TokioIo::new(upgrade.await.unwrap());
            let mut buffer = [0; 256];
            loop {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                socket.write_all(&buffer[..read]).await.unwrap();
            }
        });
        return answer(
            101,
            &[
                ("upgrade", "websocket"),
                ("connection", "Upgrade"),
                ("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
            ],
            Body::empty(),
        );
    }
    let body = axum::body::to_bytes(request.into_body(), 1 << 20).await.unwrap();
    bmc.seen.lock().unwrap().push((said.clone(), headers, body));
    let hsts = ("strict-transport-security", "max-age=31536000; includeSubdomains");
    let mainmenu = format!("{}/cgi/url_redirect.cgi?url_name=mainmenu", bmc.origin);
    match (said.as_str(), query.as_str()) {
        ("GET /novnc/include/keyboard.js", _) => {
            answer(200, &[("content-type", "application/javascript"), ("etag", "\"1-2-3\""), hsts], testing::KEYBOARD)
        }
        ("GET /novnc/include/nav_ui.js", _) => {
            answer(200, &[("content-type", "application/javascript"), ("etag", "\"4-5-6\"")], "var nav;\n")
        }
        ("GET /cgi/url_redirect.cgi", "url_name=man_ikvm_html5_bootstrap") => {
            answer(200, &[("content-type", "text/html"), hsts], as_served(testing::PAGE))
        }
        ("POST /cgi/login.cgi", _) => answer(
            302,
            &[
                ("location", mainmenu.as_str()),
                ("set-cookie", "SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT"),
                ("set-cookie", "SID=a-session; path=/; secure; HttpOnly"),
                hsts,
            ],
            Body::empty(),
        ),
        _ => answer(404, &[], "no such page"),
    }
}

/// The proxy's lines, and the log that keeps them.
fn collected() -> (Arc<Mutex<Vec<String>>>, Log) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = lines.clone();
    (lines, Arc::new(move |line| kept.lock().unwrap().push(line)))
}

/// The proxy on 127.0.0.1 in front of `upstream`, `prepared`'s files patched on the way, for five minutes: its
/// address, and its lines.
async fn proxy(upstream: Upstream, prepared: Vec<Prepared>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (lines, log) = collected();
    tokio::spawn(serve(listener, upstream, prepared, Instant::now() + Duration::from_secs(300), log));
    (at, lines)
}

/// A WebSocket's upgrade asked of `at` at `/`, as a browser asks it, with `more` headers: the connection, and the
/// answer's head.
async fn websocket(at: SocketAddr, key: &str, more: &str) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(at).await.unwrap();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {at}\r\nConnection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: http://{at}\r\n{more}\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        tokio::time::timeout(Duration::from_secs(30), stream.read_exact(&mut byte))
            .await
            .expect("the answer's head in time")
            .unwrap();
        head.push(byte[0]);
    }
    (stream, String::from_utf8(head).unwrap())
}

/// Waits a few seconds at most for a line of the proxy's that holds `text`.
async fn line_with(lines: &Mutex<Vec<String>>, text: &str) -> String {
    for _ in 0..50 {
        if let Some(line) = lines.lock().unwrap().iter().find(|line| line.contains(text)) {
            return line.clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no line with {text:?} in {:#?}", lines.lock().unwrap());
}

#[tokio::test]
async fn through_the_proxy_the_bmc_answers_with_the_patch_as_plain_http_wants_and_its_websocket_passes() {
    let bmc = stand_in().await;
    let (at, lines) = proxy(Upstream::at(&bmc.origin).unwrap(), prepared()).await;
    let proxy = format!("http://{at}");
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();

    // The script the patch changes: asked of the BMC whole, then the patch's, as the BMC's is 3.90's.
    let got = client
        .get(format!("{proxy}/novnc/include/keyboard.js"))
        .header("accept-encoding", "gzip")
        .header("if-none-match", "\"1-2-3\"")
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), StatusCode::OK);
    assert_eq!(by_name(got.headers()).get("cache-control"), Some(&vec!["no-store".to_string()]));
    assert!(!got.headers().contains_key("etag") && !got.headers().contains_key("strict-transport-security"));
    assert_eq!(got.bytes().await.unwrap(), testing::keyboard_patched());
    let asked = bmc.seen("GET /novnc/include/keyboard.js");
    assert!(!asked.contains_key("accept-encoding") && !asked.contains_key("if-none-match"), "{asked:?}");
    assert_eq!(asked["host"], at_host(&bmc.origin));

    // A script the patch leaves: as the BMC served it, asked as the browser asked.
    let got =
        client.get(format!("{proxy}/novnc/include/nav_ui.js")).header("accept-encoding", "gzip").send().await.unwrap();
    assert_eq!(got.headers()["etag"], "\"4-5-6\"");
    assert_eq!(got.bytes().await.unwrap(), "var nav;\n");
    assert_eq!(bmc.seen("GET /novnc/include/nav_ui.js")["accept-encoding"], "gzip");

    // The iKVM page: the BMC's, its session's value and CSRF token kept, the diff applied.
    let got =
        client.get(format!("{proxy}/cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap")).send().await.unwrap();
    let page = got.text().await.unwrap();
    assert_eq!(page, as_served(testing::PAGE_PATCHED));
    assert!(page.contains("value=\"c2Vzc2lvbi12YWx1ZQ==\"") && page.contains("\"a-csrf-token\""));

    // The login: its cookie without Secure, its Location the proxy's; the BMC got the browser's Origin and Referer as
    // its own, and the form.
    let got = client
        .post(format!("{proxy}/cgi/login.cgi"))
        .header("origin", &proxy)
        .header("referer", format!("{proxy}/"))
        .form(&[("name", "ADMIN"), ("pwd", "a-password")])
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), StatusCode::FOUND);
    let answered = by_name(got.headers());
    assert_eq!(answered["location"], [format!("{proxy}/cgi/url_redirect.cgi?url_name=mainmenu")]);
    assert_eq!(
        answered["set-cookie"],
        ["SID=; expires=Thu, 01 Jan 1970 00:00:00 GMT", "SID=a-session; path=/; HttpOnly"]
    );
    assert!(!answered.contains_key("strict-transport-security"));
    let asked = bmc.seen("POST /cgi/login.cgi");
    assert_eq!(
        (asked["origin"].to_str().unwrap(), asked["referer"].to_str().unwrap()),
        (bmc.origin.as_str(), format!("{}/", bmc.origin).as_str())
    );
    let body = bmc.seen.lock().unwrap().iter().find(|(said, _, _)| said == "POST /cgi/login.cgi").unwrap().2.clone();
    assert_eq!(body, "name=ADMIN&pwd=a-password");

    // The WebSocket: switched, then bytes both ways, then closed from the browser's side, which closes the BMC's.
    let (mut socket, head) = websocket(at, "dGhlIHNhbXBsZSBub25jZQ==", "Sec-WebSocket-Protocol: binary\r\n").await;
    assert!(head.starts_with("HTTP/1.1 101 Switching Protocols\r\n"), "{head}");
    assert!(head.to_ascii_lowercase().contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo=\r\n"), "{head}");
    socket.write_all(b"RFB 003.008\n").await.unwrap();
    let mut echoed = [0; 12];
    socket.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"RFB 003.008\n");
    socket.shutdown().await.unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut rest))
        .await
        .expect("the proxy closes the browser's side")
        .unwrap();
    assert!(rest.is_empty());
    let asked = bmc.seen("GET /");
    assert_eq!((asked["upgrade"].to_str().unwrap(), asked["connection"].to_str().unwrap()), ("websocket", "Upgrade"));
    assert_eq!(
        (asked["origin"].to_str().unwrap(), asked["host"].to_str().unwrap()),
        (bmc.origin.as_str(), at_host(&bmc.origin))
    );
    assert_eq!(asked["sec-websocket-protocol"], "binary");
    let closed = line_with(&lines, "the WebSocket / closed after").await;
    assert!(closed.ends_with("12 bytes to the BMC, 12 to the browser"), "{closed}");

    // A line for each request, what was done said, no cookie, password nor session's value in any.
    let lines = lines.lock().unwrap().clone();
    let said = |start: &str| {
        lines
            .iter()
            .find(|line| line[9..].starts_with(start))
            .unwrap_or_else(|| panic!("no {start:?} in {lines:#?}"))
            .clone()
    };
    let script = said("GET /novnc/include/keyboard.js 200: ");
    assert!(
        script.ends_with(&format!("patched: the BMC's was 3.90's, SHA-256 {}", sha256(testing::KEYBOARD.as_bytes()))),
        "{script}"
    );
    assert_eq!(&said("GET /novnc/include/nav_ui.js 200")[9..], "GET /novnc/include/nav_ui.js 200");
    assert!(
        said("GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap 200: ").contains(": patched in flight: ")
    );
    assert_eq!(&said("POST /cgi/login.cgi")[9..], "POST /cgi/login.cgi 302");
    assert!(
        said("GET / 101: ")
            .ends_with("the console's WebSocket, passed through to the BMC's, plain, on a connection of its own")
    );
    for secret in ["a-session", "a-password", "c2Vzc2lvbi12YWx1ZQ==", "a-csrf-token"] {
        assert!(lines.iter().all(|line| !line.contains(secret)), "{secret} in {lines:#?}");
    }
}

/// `origin`'s host and port, as a Host header says them.
fn at_host(origin: &str) -> &str {
    origin.trim_start_matches("http://")
}

/// 3.90's answer to `UID_SUPPORT.XML`, as an X10DRG-Q's BMC sent it on 14 Dec 2026: ` Content-Length: 54 ` folded onto
/// its `Content-Type`, beside `Transfer-Encoding: chunked`. The proxy takes it as RFC 9112 lets it and browsers do, the
/// fold a space, and passes on its body whole.
#[tokio::test]
async fn an_answer_with_a_folded_header_passes_as_a_browser_takes_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = "<?xml version=\"1.0\"?><IPMI><UID_SUPPORT SUP=\"1\"/></IPMI>";
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut asked = vec![0u8; 4096];
        let _ = socket.read(&mut asked).await.unwrap();
        let answer = format!(
            "HTTP/1.1 200 OK\r\nX-Frame-Options: SAMEORIGIN\r\nContent-Type: application/xml\r\n Content-Length: 54 \r\n\
             Transfer-Encoding: chunked\r\nDate: Mon, 14 Dec 2026 10:35:45 GMT\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        );
        socket.write_all(answer.as_bytes()).await.unwrap();
    });
    let (at, _) = proxy(Upstream::at(&origin).unwrap(), prepared()).await;
    let got = reqwest::Client::new()
        .post(format!("http://{at}/cgi/ipmi.cgi"))
        .body("UID_SUPPORT.XML=(0,0)&time_stamp=x")
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), StatusCode::OK);
    let kind = got.headers()["content-type"].to_str().unwrap().to_string();
    assert!(kind.starts_with("application/xml ") && kind.trim_end().ends_with("Content-Length: 54"), "{kind}");
    assert_eq!(got.text().await.unwrap(), body);
}

#[tokio::test]
async fn a_bmc_that_doesnt_answer_is_a_bad_gateway_said_and_the_proxy_stops_at_its_deadline() {
    // Nothing listens on port 1.
    let (at, lines) = proxy(Upstream::at("http://127.0.0.1:1").unwrap(), prepared()).await;
    let got = reqwest::Client::new().get(format!("http://{at}/cgi/logout.cgi?time_stamp=now")).send().await.unwrap();
    assert_eq!(got.status(), StatusCode::BAD_GATEWAY);
    assert!(got.text().await.unwrap().starts_with("x10-ikvm-fix preview: the BMC: error sending request"));
    let line = line_with(&lines, "GET /cgi/logout.cgi?… 502: the BMC: ").await;
    assert!(!line.contains("time_stamp"), "{line}");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_, log) = collected();
    let started = Instant::now();
    serve(listener, Upstream::at("http://127.0.0.1:1").unwrap(), prepared(), started + Duration::from_millis(200), log)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ---------------------------------------------------------------------------------------------------------------------
// A real BMC, by hand.

/// The `Sec-WebSocket-Accept` a server answers `key` with (RFC 6455, 4.2.2).
fn accept(key: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
}

/// A setting of the test against a real BMC, from the environment.
fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!(
            "{name} isn't set: the test against a real BMC takes BMC_URL, BMC_USER, BMC_PASSWORD and BMC_FIRMWARE_ZIP"
        )
    })
}

/// The proxy on 127.0.0.1 in front of a real BMC running stock 3.90, the patch made from Supermicro's zip on the way:
/// the login page loads; signing in gives a cookie a browser keeps from plain HTTP; the three scripts come back the
/// patch's; the iKVM page comes back the patch's, its tags filled in, without Bootstrap's container and jumbotron; one
/// WebSocket upgrade passes, its first frame the console's RFB greeting, and is then closed; then the session is signed
/// out, whatever came of the rest. Eight requests reach the BMC, nine if its login page redirects once, none twice;
/// never `main_fw_upload` nor `topmenu_fw_update`, either of which would put the BMC in update mode. Run by hand:
///
///     BMC_URL=https://192.0.2.10 BMC_USER=ADMIN BMC_PASSWORD=… BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip \
///     BMC_CERT_SHA256=… cargo test --test preview -- --ignored --nocapture
///
/// BMC_CERT_SHA256, as `x10-ikvm-fix cert` prints it, for a BMC with its own self-signed certificate.
#[tokio::test]
#[ignore = "a real BMC running stock 3.90: by hand, with BMC_URL, BMC_USER, BMC_PASSWORD and BMC_FIRMWARE_ZIP"]
async fn the_real_bmc_through_the_preview() {
    let loaded = load(&std::fs::read(setting("BMC_FIRMWARE_ZIP")).unwrap(), &X10_390).unwrap();
    assert!(loaded.known, "{:?}", loaded.said);
    let prepared = prepare(&Image::parse(&loaded.image).unwrap(), &X10_390).unwrap();
    let trust = match std::env::var("BMC_CERT_SHA256") {
        Ok(sha) => Trust::pinned(&sha).unwrap(),
        Err(_) => Trust::System,
    };
    let form = [("name", setting("BMC_USER")), ("pwd", setting("BMC_PASSWORD"))];
    let bmc = setting("BMC_URL");
    let (at, lines) = proxy(Upstream::bmc(&bmc, trust.config().unwrap()).unwrap(), prepared.clone()).await;
    let proxy = format!("http://{at}");
    println!("the proxy at {proxy}");
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();
    let last = |lines: &Mutex<Vec<String>>| lines.lock().unwrap().last().cloned().unwrap_or_default();

    // The login page, a redirect followed once at most.
    let mut got = client.get(format!("{proxy}/")).send().await.unwrap();
    if got.status().is_redirection() {
        let location = got.headers()["location"].to_str().unwrap().to_string();
        assert!(!location.contains(bmc.trim_start_matches("https://")), "a Location the BMC's: {location}");
        let next = if location.starts_with('/') { format!("{proxy}{location}") } else { location };
        got = client.get(next).send().await.unwrap();
    }
    assert_eq!(got.status(), StatusCode::OK, "{}", last(&lines));
    let page = got.text().await.unwrap();
    assert!(
        page.to_ascii_lowercase().contains("login"),
        "the login page, {} bytes, says nothing of a login",
        page.len()
    );

    // Signed in as the login page signs in: a cookie a browser keeps from plain HTTP.
    let got = client
        .post(format!("{proxy}/cgi/login.cgi"))
        .header("referer", format!("{proxy}/"))
        .header("origin", &proxy)
        .form(&form)
        .send()
        .await
        .unwrap();
    assert!(got.status().is_success(), "{}", last(&lines));
    let cookies: Vec<String> =
        got.headers().get_all("set-cookie").iter().map(|cookie| cookie.to_str().unwrap().to_string()).collect();
    assert!(
        cookies
            .iter()
            .all(|cookie| cookie.split(';').skip(1).all(|attribute| !attribute.trim().eq_ignore_ascii_case("secure"))),
        "a Secure cookie reached the browser over plain HTTP"
    );
    let sid = cookies
        .iter()
        .filter_map(|cookie| cookie.split(';').next()?.trim().strip_prefix("SID="))
        .find(|sid| !sid.is_empty())
        .map(String::from)
        .expect("no session from the login: the BMC refused it");
    let cookie = format!("SID={sid}");

    // What follows, signed in, is checked whole, each failure said, and the session signed out whatever came of it.
    let mut failed: Vec<String> = Vec::new();

    // The three scripts, each the patch's, the BMC's being 3.90's.
    for one in &prepared {
        let Kind::Script { patched } = &one.kind else { continue };
        let got = client
            .get(format!("{proxy}{}", one.patch.path))
            .header("cookie", &cookie)
            .header("referer", format!("{proxy}/cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap"))
            .header("accept-encoding", "gzip, deflate")
            .send()
            .await
            .unwrap();
        let status = got.status();
        if status != StatusCode::OK || got.bytes().await.unwrap() != *patched {
            failed.push(format!("{} isn't the patch's ({status}): {}", one.patch.path, last(&lines)));
        }
    }
    let patched_page = prepared
        .iter()
        .find_map(|one| match &one.kind {
            Kind::Page { patched, .. } => Some(patched.clone()),
            Kind::Script { .. } => None,
        })
        .expect("the patch changes the iKVM page");

    // The iKVM page, as its launcher opens it: the patch's, filled in as the BMC filled 3.90's.
    let got = client
        .get(format!("{proxy}/cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap"))
        .header("cookie", &cookie)
        .header("referer", format!("{proxy}/cgi/url_redirect.cgi?url_name=man_ikvm_html5"))
        .send()
        .await
        .unwrap();
    let status = got.status();
    let page = got.text().await.unwrap();
    if status != StatusCode::OK || served::fills(&patched_page, &page).is_none() {
        failed.push(format!("the iKVM page isn't the patch's ({status}): {}", last(&lines)));
    }
    if page.contains("class=\"jumbotron\"") || page.matches("<div class=\"container\">").count() != 1 {
        failed.push("the iKVM page has the jumbotron, or a container but the Virtual Media dialog's".into());
    }

    // One WebSocket, the console's, asked as Safari asks it: switched, its first frame the BMC's RFB greeting, then
    // closed.
    let mut nonce = [0; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce).unwrap();
    let key = base64::engine::general_purpose::STANDARD.encode(nonce);
    let safari = "User-Agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.2 Safari/605.1.15\r\n\
                  Pragma: no-cache\r\nCache-Control: no-cache\r\nSec-WebSocket-Protocol: binary\r\n\
                  Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\nAccept-Encoding: gzip, deflate\r\n";
    let (mut socket, head) = websocket(at, &key, &format!("{safari}Cookie: {cookie}\r\n")).await;
    if !head.starts_with("HTTP/1.1 101 ") {
        failed.push(format!("the WebSocket: {}: {}", head.lines().next().unwrap_or_default(), last(&lines)));
    } else if !head
        .to_ascii_lowercase()
        .contains(&format!("sec-websocket-accept: {}\r\n", accept(&key).to_ascii_lowercase()))
    {
        failed.push("the WebSocket's accept isn't its key's".into());
    } else {
        let mut frame = [0; 2];
        match tokio::time::timeout(Duration::from_secs(10), socket.read_exact(&mut frame)).await {
            Ok(Ok(_)) if frame[0] & 0x0f == 2 && frame[1] & 0x80 == 0 => {
                let mut greeting = vec![0; usize::from(frame[1] & 0x7f).min(125)];
                socket.read_exact(&mut greeting).await.unwrap();
                println!("the BMC's first frame: {:?}", String::from_utf8_lossy(&greeting));
                if !greeting.starts_with(b"RFB ") {
                    failed.push(format!(
                        "the WebSocket's first frame isn't an RFB greeting: {:?}",
                        String::from_utf8_lossy(&greeting)
                    ));
                }
            }
            Ok(Ok(_)) => failed.push(format!("the WebSocket's first frame isn't an unmasked binary one: {frame:02x?}")),
            Ok(Err(error)) => failed.push(format!("the WebSocket's first frame: {error}")),
            Err(_) => failed.push("no frame on the WebSocket within 10 s".into()),
        }
        // A close frame, status 1000, masked as a client's are.
        let mask = [0x37, 0xfa, 0x21, 0x3d];
        socket
            .write_all(&[0x88, 0x82, mask[0], mask[1], mask[2], mask[3], 0x03 ^ mask[0], 0xe8 ^ mask[1]])
            .await
            .unwrap();
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut rest)).await;
    }
    drop(socket);

    // Signed out, as the menu's Logout does.
    let got = client
        .get(format!("{proxy}/cgi/logout.cgi?time_stamp={}", encode_uri_component(&js_date(now()))))
        .header("cookie", &cookie)
        .header("referer", format!("{proxy}/cgi/url_redirect.cgi?url_name=topmenu"))
        .send()
        .await
        .unwrap();
    if !got.status().is_success() {
        failed.push(format!("the logout: {}", last(&lines)));
    }

    if failed.is_empty() {
        line_with(&lines, "the WebSocket / ").await;
    }
    let lines = lines.lock().unwrap().clone();
    for line in &lines {
        println!("{line}");
    }
    assert!(failed.is_empty(), "{failed:#?}");
    let requests = lines.iter().filter(|line| !line[9..].starts_with("the WebSocket")).count();
    assert!(requests <= 9, "{requests} requests reached the BMC");
    assert!(lines.iter().all(|line| !line.contains("fw_upload") && !line.contains("fw_update")));
    assert!(lines.iter().all(|line| !line.contains(&sid)), "the session's value in the log");
}
