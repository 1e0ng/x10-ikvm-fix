//! `preview`: the patched iKVM/HTML5 console tried in your own browser against the real BMC, with nothing flashed. A
//! reverse proxy forwards every request to the BMC, over TLS taken only as `--cert-sha256` or the system's trust says
//! ([`Upstream::bmc`]), and passes the console's WebSocket through. On the way, the patched scripts take the place of
//! the BMC's, each only where the BMC's is 3.90's by its SHA-256, or an earlier version's of this tool, and the iKVM page
//! comes with the diff applied in flight (crate::live), each made from your own copy of Supermicro's image as `build`
//! makes them; anything else passes as the BMC served it, and so does a file that is neither, its line in the log saying
//! so.
//!
//! It keeps no credentials and adds none: you sign in through it as at the BMC itself, and your session, the BMC's own
//! cookie, only passes through. It logs each request's method, path and status and what it did, never a cookie, a body,
//! nor a query's values but the page's name ([`logged`]); and stops at the end of `--for`, 8 hours at most
//! ([`parse_for`]).
//!
//! **Plain HTTP**, on 127.0.0.1 unless `--listen` says another address, for a short test: no certificate to make.
//! What plain HTTP would break, the proxy mends ([`to_bmc`], [`to_browser`]): the BMC's cookies lose `Secure`, for
//! which a browser refuses them from plain HTTP; its `Strict-Transport-Security` is dropped, and its `Location`s name
//! the proxy; the browser's `Origin` and `Referer` reach the BMC as its own pages' would. The viewer builds its
//! WebSocket's address from the page's own: ws:// on plain HTTP, which the proxy opens on to the BMC as wss://.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue, UPGRADE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::live::{self, Passed, Prepared};
use crate::time::{clock, now, shown};
use crate::tls::Address;

/// Where the proxy listens unless `--listen` says otherwise: this computer alone.
pub const LISTEN: &str = "127.0.0.1:8080";

/// The longest the proxy runs, and how long it runs without `--for`.
pub const LONGEST: Duration = Duration::from_secs(8 * 3_600);

/// The most a browser's request body may hold: a page's form, or an ISO image's piece for Virtual Media.
const BODY_LIMIT: usize = 64 << 20;

/// How long the BMC has to take a connection, to answer a request whole, and to answer a WebSocket's upgrade.
const CONNECT_WITHIN: Duration = Duration::from_secs(15);
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
const UPGRADE_WITHIN: Duration = Duration::from_secs(30);

/// Headers of one connection, not of the request or the answer, never forwarded (RFC 9110, 7.6.1), nor those a
/// `Connection` names; but a WebSocket upgrade's own `Connection` and `Upgrade`.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// What a browser sends that would have the BMC answer a file to be checked with less than its own bytes, whole and
/// unzipped: "not modified", a range, or a compressed body.
const NOT_WHOLE: &[&str] =
    &["accept-encoding", "if-match", "if-modified-since", "if-none-match", "if-range", "if-unmodified-since", "range"];

/// What the BMC says of its own bytes, which a file the patch replaced no longer has.
const OF_ITS_BYTES: &[&str] = &[
    "accept-ranges",
    "cache-control",
    "content-encoding",
    "content-md5",
    "content-range",
    "etag",
    "expires",
    "last-modified",
];

// ---------------------------------------------------------------------------------------------------------------------
// The settings.

/// `--for`'s duration: a whole number of seconds, minutes or hours, `45s`, `90m` or `2h`, more than none and at most
/// [`LONGEST`].
pub fn parse_for(text: &str) -> Result<Duration> {
    let unit_at = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|&at| at > 0)
        .ok_or_else(|| anyhow!("--for {text:?}: a whole number and its unit, 45s, 90m or 2h"))?;
    let (number, unit) = text.split_at(unit_at);
    let number: u64 = number.parse().with_context(|| format!("--for {text:?}"))?;
    let seconds = match unit {
        "s" => Some(number),
        "m" => number.checked_mul(60),
        "h" => number.checked_mul(3_600),
        _ => bail!("--for {text:?}: its unit is s, m or h"),
    };
    let seconds = seconds
        .filter(|&seconds| seconds > 0 && seconds <= LONGEST.as_secs())
        .ok_or_else(|| anyhow!("--for {text:?}: more than none, and {} hours at most", LONGEST.as_secs() / 3_600))?;
    Ok(Duration::from_secs(seconds))
}

// ---------------------------------------------------------------------------------------------------------------------
// The headers.

/// The proxy's own origin, as the browser addressed it by its `Host`: `http://127.0.0.1:8080`.
pub fn proxy_origin(headers: &HeaderMap) -> Result<String> {
    let host = headers.get(HOST).ok_or_else(|| anyhow!("the request has no Host"))?;
    let host = host.to_str().map_err(|_| anyhow!("the request's Host isn't text"))?;
    ensure!(
        !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)),
        "the request's Host {host:?} isn't a host and port"
    );
    Ok(format!("http://{host}"))
}

/// The lowercase names `headers`' `Connection` lists.
fn named_by_connection(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether `headers` ask to upgrade the connection to a WebSocket, as the console's viewer asks.
pub fn is_websocket(headers: &HeaderMap) -> bool {
    headers
        .get(UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("websocket"))
        && named_by_connection(headers).iter().any(|name| name == "upgrade")
}

/// Whether the header `name` belongs to one connection alone, `named` those its `Connection` lists: but a WebSocket
/// upgrade's `Connection` and `Upgrade`.
fn of_one_connection(name: &str, named: &[String], websocket: bool) -> bool {
    if websocket && (name == "connection" || name == "upgrade") {
        return false;
    }
    HOP_BY_HOP.contains(&name) || named.iter().any(|named| named == name)
}

/// `value` with the origin `from` at its start, alone or before a path or query, `to` in its place: none if it doesn't
/// start so.
pub fn rebased(value: &str, from: &str, to: &str) -> Option<String> {
    let rest = value.strip_prefix(from)?;
    (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?')).then(|| format!("{to}{rest}"))
}

/// The header `name`'s `value` as text: an error for one that isn't.
fn text<'a>(name: &str, value: &'a HeaderValue) -> Result<&'a str> {
    value.to_str().map_err(|_| anyhow!("its {name} isn't text"))
}

/// `value`, an address in the header `name`, with `to` in place of any of the origins `from` it starts with; as it
/// came otherwise.
fn rewritten(name: &str, value: &HeaderValue, from: &[&str], to: &str) -> Result<HeaderValue> {
    let address = text(name, value)?;
    match from.iter().find_map(|from| rebased(address, from, to)) {
        Some(address) => {
            HeaderValue::from_str(&address).map_err(|_| anyhow!("its {name}, rewritten, isn't a header's value"))
        }
        None => Ok(value.clone()),
    }
}

/// The browser's request headers as the BMC is to get them: none of one connection's, but a WebSocket upgrade's; no
/// `Host`, which the client sets to the BMC's name, nor `Content-Length`, which it sets for the body it sends; `Origin`
/// and `Referer` that are the proxy's own origin, `proxy`, made the BMC's, `bmc`, as the BMC's pages would send them;
/// and for a file the patch may replace (`checked`), nothing that would have the BMC answer with less than its own
/// bytes, whole and unzipped ([`NOT_WHOLE`]). The cookie passes as it came.
pub fn to_bmc(headers: &HeaderMap, proxy: &str, bmc: &str, checked: bool) -> Result<HeaderMap> {
    let websocket = is_websocket(headers);
    let named = named_by_connection(headers);
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let lower = name.as_str();
        if lower == "host"
            || lower == "content-length"
            || of_one_connection(lower, &named, websocket)
            || (checked && NOT_WHOLE.contains(&lower))
        {
            continue;
        }
        let value = match lower {
            "origin" | "referer" => rewritten(lower, value, &[proxy], bmc)?,
            _ => value.clone(),
        };
        out.append(name.clone(), value);
    }
    if websocket {
        out.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    }
    Ok(out)
}

/// A cookie the BMC sets, `Set-Cookie`'s value, as a browser keeps it from the proxy over plain HTTP: without `Secure`,
/// for which a browser refuses it from plain HTTP, nor `Domain`, a name of the BMC's that isn't the proxy's, nor
/// `SameSite=None`, which wants `Secure`. Its name and value, and every other attribute, as they came.
pub fn for_plain_http(cookie: &str) -> String {
    let (pair, attributes) = cookie.split_once(';').unwrap_or((cookie, ""));
    let mut kept = vec![pair.trim()];
    for attribute in attributes.split(';').map(str::trim).filter(|attribute| !attribute.is_empty()) {
        let (name, value) =
            attribute.split_once('=').map_or((attribute, ""), |(name, value)| (name.trim(), value.trim()));
        let secure_only = name.eq_ignore_ascii_case("secure")
            || name.eq_ignore_ascii_case("domain")
            || (name.eq_ignore_ascii_case("samesite") && value.eq_ignore_ascii_case("none"));
        if !secure_only {
            kept.push(attribute);
        }
    }
    kept.join("; ")
}

/// The BMC's answer's headers as the browser is to get them from the proxy's own origin, `proxy`, over plain HTTP: none
/// of one connection's, but a WebSocket upgrade's (`websocket`), nor `Content-Length`, which the proxy sets for the
/// body it sends; no `Strict-Transport-Security`, which a browser ignores from plain HTTP; a `Location` or
/// `Content-Location` at the BMC's origin, `bmc`, made the proxy's; each cookie as a browser keeps it from plain HTTP
/// ([`for_plain_http`]); and for a file the patch replaced (`replaced`), nothing the BMC says of its own bytes
/// ([`OF_ITS_BYTES`]), and `Cache-Control: no-store`, so that no browser keeps it for longer than the preview.
pub fn to_browser(headers: &HeaderMap, proxy: &str, bmc: &str, websocket: bool, replaced: bool) -> Result<HeaderMap> {
    let named = named_by_connection(headers);
    let bmc_443 = format!("{bmc}:443");
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let lower = name.as_str();
        if lower == "content-length"
            || lower == "strict-transport-security"
            || of_one_connection(lower, &named, websocket)
            || (replaced && OF_ITS_BYTES.contains(&lower))
        {
            continue;
        }
        let value = match lower {
            "location" | "content-location" => rewritten(lower, value, &[bmc, &bmc_443], proxy)?,
            "set-cookie" => HeaderValue::from_str(&for_plain_http(text(lower, value)?))
                .map_err(|_| anyhow!("its set-cookie, rewritten, isn't a header's value"))?,
            _ => value.clone(),
        };
        out.append(name.clone(), value);
    }
    if replaced {
        out.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------------
// The log.

/// How the log names a request: its method and path, and of its query only the page it opens, `url_name`, if that is
/// a plain name; never a cookie, a body, nor any other value a query holds.
pub fn logged(method: &Method, path: &str, query: Option<&str>) -> String {
    let page = live::url_name(query)
        .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    match (page, query) {
        (Some(page), _) => format!("{method} {path}?url_name={page}"),
        (None, Some(query)) if !query.is_empty() => format!("{method} {path}?…"),
        _ => format!("{method} {path}"),
    }
}

/// Where the proxy's lines go: standard output, or a test's list.
pub type Log = Arc<dyn Fn(String) + Send + Sync>;

// ---------------------------------------------------------------------------------------------------------------------
// The proxy.

/// The BMC the proxy forwards to: its origin, as browsers address it; a client for it that keeps no cookie and follows
/// no redirect; and where a WebSocket's own connection goes, by what `Host`, and its TLS.
pub struct Upstream {
    pub origin: String,
    client: reqwest::Client,
    address: SocketAddr,
    host: String,
    server_name: rustls::pki_types::ServerName<'static>,
    tls: Option<Arc<ClientConfig>>,
}

impl Upstream {
    /// The BMC at `url`, `https://HOST[:PORT]`, resolved once, its certificate taken only as `tls` says.
    pub fn bmc(url: &str, tls: Arc<ClientConfig>) -> Result<Upstream> {
        let target = Address::parse(url)?;
        ensure!(target.https, "{url}: the BMC's https:// address");
        let address = target.resolve()?;
        let client = Upstream::client().use_preconfigured_tls(ClientConfig::clone(&tls)).build()?;
        Ok(Upstream {
            origin: target.origin(),
            client,
            address,
            host: target.host,
            server_name: target.server_name,
            tls: Some(tls),
        })
    }

    /// A stand-in at `origin`, `http://127.0.0.1:<port>`, for a test.
    pub fn at(origin: &str) -> Result<Upstream> {
        let origin = origin.trim_end_matches('/');
        let host = origin
            .strip_prefix("http://")
            .ok_or_else(|| anyhow!("a stand-in's origin is http://<address>:<port>, not {origin}"))?;
        let address: SocketAddr =
            host.parse().with_context(|| format!("a stand-in's origin is http://<address>:<port>, not {origin}"))?;
        let server_name = rustls::pki_types::ServerName::IpAddress(address.ip().into());
        Ok(Upstream {
            origin: origin.to_string(),
            client: Upstream::client().build()?,
            address,
            host: host.to_string(),
            server_name,
            tls: None,
        })
    }

    /// The client to the BMC, which takes an answer's header folded onto the line before it as RFC 9112 (5.2) lets a
    /// proxy, each fold replaced by a space before it is forwarded, as browsers take it: 3.90's `UID_SUPPORT.XML`
    /// answers ` Content-Length: 54 `, a line beginning with a space, beside `Transfer-Encoding: chunked`, and without
    /// this its every answer would be a 502, the top menu's fields left blank.
    fn client() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .http1_allow_obsolete_multiline_headers_in_responses(true)
            .connect_timeout(CONNECT_WITHIN)
    }

    /// A connection to the BMC of a WebSocket's own, as a browser opens one: over TLS, its certificate taken as the
    /// client's are, to the BMC; plain, to a stand-in.
    async fn connect(&self) -> Result<Box<dyn Socket>> {
        let tcp = tokio::time::timeout(CONNECT_WITHIN, TcpStream::connect(self.address))
            .await
            .map_err(|_| anyhow!("no connection to {} within {} s", self.address, CONNECT_WITHIN.as_secs()))?
            .with_context(|| format!("connecting to {}", self.address))?;
        match &self.tls {
            Some(tls) => {
                let tls = tokio_rustls::TlsConnector::from(tls.clone())
                    .connect(self.server_name.clone(), tcp)
                    .await
                    .with_context(|| format!("TLS with {}", self.host))?;
                Ok(Box::new(tls))
            }
            None => Ok(Box::new(tcp)),
        }
    }
}

/// A connection to the BMC, over TLS or not.
trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}

/// The most the head of the BMC's answer to a WebSocket's handshake may hold.
const HEAD_LIMIT: usize = 16 << 10;

/// A header's name as browsers write it on the wire: `Sec-WebSocket-Key`, `User-Agent`, `Cookie`. The proxy's own
/// server reads names in lowercase. Sent its handshake through an HTTP client, the names in lowercase, perhaps on a
/// connection already used, the BMC answers with its login page; written as a browser writes it, on a connection of
/// its own, it switches.
pub fn browser_case(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("sec-websocket-") {
        return format!("Sec-WebSocket-{}", browser_case(rest));
    }
    name.split('-')
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map(|first| first.to_ascii_uppercase().to_string() + letters.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// A WebSocket's handshake as the BMC is to get it, on a connection of its own: `GET path`, `Host` first, then
/// `headers`, [`to_bmc`]'s, each name as browsers write it ([`browser_case`]).
pub fn handshake(path: &str, host: &str, headers: &HeaderMap) -> Vec<u8> {
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n").into_bytes();
    for (name, value) in headers {
        request.extend_from_slice(browser_case(name.as_str()).as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    request
}

/// The status and headers of `head`, the BMC's answer's head up to its blank line: `HTTP/1.1 101 Switching
/// Protocols`, then a header a line.
pub fn answer_head(head: &[u8]) -> Result<(StatusCode, HeaderMap)> {
    let mut lines = head.split(|&byte| byte == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let status = lines.next().and_then(|line| std::str::from_utf8(line).ok()).unwrap_or_default();
    let code = match status.split(' ').collect::<Vec<_>>()[..] {
        [version, code, ..] if version.starts_with("HTTP/1.") => {
            code.parse::<u16>().ok().and_then(|code| StatusCode::from_u16(code).ok())
        }
        _ => None,
    };
    let code = code.ok_or_else(|| anyhow!("the BMC's answer starts {status:?}, no HTTP status line"))?;
    let mut headers = HeaderMap::new();
    for line in lines.take_while(|line| !line.is_empty()) {
        let colon = line
            .iter()
            .position(|&byte| byte == b':')
            .ok_or_else(|| anyhow!("the BMC's answer has a header line with no colon"))?;
        let name = HeaderName::from_bytes(line[..colon].trim_ascii())
            .map_err(|_| anyhow!("the BMC's answer has a header's name that isn't one"))?;
        let value = HeaderValue::from_bytes(line[colon + 1..].trim_ascii())
            .map_err(|_| anyhow!("the BMC's answer's {name} isn't a header's value"))?;
        headers.append(name, value);
    }
    Ok((code, headers))
}

/// The head of the answer on `socket`, read up to its blank line and no further, so the WebSocket's first bytes stay
/// on the connection.
async fn read_head(socket: &mut Box<dyn Socket>) -> Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        ensure!(head.len() < HEAD_LIMIT, "the BMC's answer's head runs past {HEAD_LIMIT} bytes");
        ensure!(socket.read(&mut byte).await? == 1, "the BMC closed the connection within its answer's head");
        head.push(byte[0]);
    }
    Ok(head)
}

/// What every request's answer needs.
struct Shared {
    upstream: Upstream,
    prepared: Vec<Prepared>,
    log: Log,
}

/// A request the proxy couldn't forward: the status it answers the browser with, and why.
struct Failed(StatusCode, String);

/// The BMC's failure to answer, said without the address asked, whose query isn't for the log.
fn bmc_failed(error: reqwest::Error) -> Failed {
    Failed(StatusCode::BAD_GATEWAY, format!("the BMC: {:#}", anyhow::Error::from(error.without_url())))
}

fn response(status: StatusCode, headers: HeaderMap, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// The proxy's own answer, in a line of text.
fn plain(status: StatusCode, text: &str) -> Response<Full<Bytes>> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response(status, headers, Bytes::from(format!("x10-ikvm-fix preview: {text}\n")))
}

/// The proxy: every connection `listener` accepts served, HTTP/1.1 with upgrades, each request forwarded to
/// `upstream`, the files of `prepared` patched on the way, until `until`; a line in `log` for each.
pub async fn serve(
    listener: TcpListener,
    upstream: Upstream,
    prepared: Vec<Prepared>,
    until: tokio::time::Instant,
    log: Log,
) -> Result<()> {
    let shared = Arc::new(Shared { upstream, prepared, log });
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => accepted.context("accepting a connection")?.0,
            () = tokio::time::sleep_until(until) => return Ok(()),
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let shared = shared.clone();
                async move { Ok::<_, Infallible>(answer(&shared, request).await) }
            });
            // A connection's end, as a browser ends an idle one, is no failure: each request's line says what became
            // of it.
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).with_upgrades().await;
        });
    }
}

/// The answer to one request, and its line in the log.
async fn answer(shared: &Shared, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let at = now();
    let said = logged(request.method(), request.uri().path(), request.uri().query());
    let (response, what) = match forward(shared, request).await {
        Ok(done) => done,
        Err(Failed(status, why)) => (plain(status, &why), why),
    };
    let what = if what.is_empty() { String::new() } else { format!(": {what}") };
    (shared.log)(format!("{} {said} {}{what}", clock(at), response.status().as_u16()));
    response
}

/// `request` forwarded to the BMC, and its answer as the browser is to get it, with what was done to it.
async fn forward(shared: &Shared, mut request: Request<Incoming>) -> Result<(Response<Full<Bytes>>, String), Failed> {
    let proxy =
        proxy_origin(request.headers()).map_err(|error| Failed(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    let bmc = shared.upstream.origin.as_str();
    let path = request.uri().path_and_query().map_or("/", |path| path.as_str()).to_string();
    let url = format!("{bmc}{path}");
    let websocket = is_websocket(request.headers());
    let prepared = if request.method() == Method::GET && !websocket {
        live::requested(&shared.prepared, request.uri().path(), request.uri().query())
    } else {
        None
    };
    let headers = to_bmc(request.headers(), &proxy, bmc, prepared.is_some())
        .map_err(|error| Failed(StatusCode::BAD_REQUEST, format!("the browser's request: {error:#}")))?;
    if websocket {
        let browser = hyper::upgrade::on(&mut request);
        return upgrade(shared, request.uri().path(), &path, &headers, &proxy, browser).await;
    }
    let method = request.method().clone();
    let body = match Limited::new(request.into_body(), BODY_LIMIT).collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) if error.is::<LengthLimitError>() => {
            return Err(Failed(StatusCode::PAYLOAD_TOO_LARGE, format!("a body over {BODY_LIMIT} bytes")));
        }
        Err(error) => return Err(Failed(StatusCode::BAD_REQUEST, format!("the browser's body: {error}"))),
    };
    let mut sent = shared.upstream.client.request(method.clone(), &url).headers(headers).timeout(ANSWER_WITHIN);
    if !body.is_empty() || matches!(method, Method::POST | Method::PUT | Method::PATCH) {
        sent = sent.body(body);
    }
    let answer = sent.send().await.map_err(bmc_failed)?;
    let status = answer.status();
    let headers = answer.headers().clone();
    let bytes = answer.bytes().await.map_err(bmc_failed)?;
    let (bytes, replaced, what) = match prepared {
        Some(prepared) if status == StatusCode::OK => match live::pass(prepared, &bytes) {
            Passed::Patched { bytes, said } => (Bytes::from(bytes), true, said),
            Passed::Original { said } => (bytes, false, said),
        },
        Some(prepared) => (
            bytes,
            false,
            format!("NOT patched, passed through as served: the BMC answered {status} for {}", prepared.patch.path),
        ),
        None => (bytes, false, String::new()),
    };
    let headers = to_browser(&headers, &proxy, bmc, false, replaced)
        .map_err(|error| Failed(StatusCode::BAD_GATEWAY, format!("the BMC's answer: {error:#}")))?;
    Ok((response(status, headers, bytes), what))
}

/// A WebSocket upgrade, the console's, at `path` (`target` with its query): its handshake sent on to the BMC on a
/// connection of its own, as a browser writes it ([`handshake`]); and if the BMC switches protocols, the browser's
/// connection and the BMC's joined, byte for byte, until either closes, with a line in the log when they do.
async fn upgrade(
    shared: &Shared,
    path: &str,
    target: &str,
    headers: &HeaderMap,
    proxy: &str,
    browser: OnUpgrade,
) -> Result<(Response<Full<Bytes>>, String), Failed> {
    let upstream = &shared.upstream;
    let opened = tokio::time::timeout(UPGRADE_WITHIN, async {
        let mut socket = upstream.connect().await?;
        socket.write_all(&handshake(target, &upstream.host, headers)).await.context("sending the handshake")?;
        let head = read_head(&mut socket).await?;
        anyhow::Ok((socket, head))
    })
    .await;
    let (mut socket, head) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(error)) => return Err(Failed(StatusCode::BAD_GATEWAY, format!("the BMC: {error:#}"))),
        Err(_) => {
            return Err(Failed(
                StatusCode::GATEWAY_TIMEOUT,
                format!("the BMC didn't answer the WebSocket's handshake within {} s", UPGRADE_WITHIN.as_secs()),
            ));
        }
    };
    let (status, answered) =
        answer_head(&head).map_err(|error| Failed(StatusCode::BAD_GATEWAY, format!("{error:#}")))?;
    if status != StatusCode::SWITCHING_PROTOCOLS {
        return Err(Failed(
            StatusCode::BAD_GATEWAY,
            format!("the BMC didn't take the WebSocket: it answered {status}"),
        ));
    }
    let headers = to_browser(&answered, proxy, &upstream.origin, true, false)
        .map_err(|error| Failed(StatusCode::BAD_GATEWAY, format!("the BMC's answer: {error:#}")))?;
    let (log, path) = (shared.log.clone(), path.to_string());
    tokio::spawn(async move {
        let opened = Instant::now();
        let ended = match browser.await {
            Ok(browser) => match tokio::io::copy_bidirectional(&mut TokioIo::new(browser), &mut socket).await {
                Ok((to_bmc, to_browser)) => {
                    format!(
                        "closed after {} s: {to_bmc} bytes to the BMC, {to_browser} to the browser",
                        opened.elapsed().as_secs()
                    )
                }
                // The BMC ends its side without TLS's close_notify, as it does after a WebSocket's close.
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                    format!(
                        "closed by the BMC after {} s, without TLS's close_notify, as it closes them",
                        opened.elapsed().as_secs()
                    )
                }
                Err(error) => format!("ended after {} s: {error}", opened.elapsed().as_secs()),
            },
            Err(error) => format!("never joined: the browser's side: {error}"),
        };
        log(format!("{} the WebSocket {path} {ended}", clock(now())));
    });
    let over = if upstream.tls.is_some() { "over TLS" } else { "plain" };
    Ok((
        response(status, headers, Bytes::new()),
        format!("the console's WebSocket, passed through to the BMC's, {over}, on a connection of its own"),
    ))
}

/// `preview`: the proxy on `listen`, in front of `upstream` with `prepared`'s files patched, until `lasting` is up; each
/// request's line on standard output as it goes. What it says at the end.
pub async fn run(
    listen: SocketAddr,
    lasting: Duration,
    upstream: Upstream,
    prepared: Vec<Prepared>,
    trust: &str,
) -> Result<String> {
    let listener = TcpListener::bind(listen).await.with_context(|| format!("listening on {listen}"))?;
    let at = listener.local_addr()?;
    let until = now() + lasting.as_secs() as i64;
    let patched: Vec<&str> = prepared.iter().map(|one| one.patch.path).collect();
    println!(
        "The patched iKVM console's preview, in front of the BMC at {}, its certificate {trust}:",
        upstream.origin
    );
    println!("  open http://{at}/ in your browser, sign in as at the BMC, then Remote Control > iKVM/HTML5.");
    println!(
        "  Patched on the way, each only where the BMC's is 3.90's, or an earlier version's of this tool: {}.",
        patched.join(", ")
    );
    println!("  No login kept or added; each request logged by its path and status, never a cookie or a body.");
    println!("  Runs until {}, or Ctrl-C.", shown(until));
    let log: Log = Arc::new(|line| println!("{line}"));
    serve(listener, upstream, prepared, tokio::time::Instant::now() + lasting, log).await?;
    Ok(format!("The preview's time is up, at {}: http://{at}/ no longer answers\n", shown(now())))
}
