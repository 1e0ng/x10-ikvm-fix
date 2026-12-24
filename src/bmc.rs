//! The BMC's web interface, ATEN's on 3.90, as its own pages use it, read from 3.90's web filesystem:
//!
//! - **Signing in** ([`Bmc::login`]): the login page posts its fields `name` and `pwd` to `/cgi/login.cgi`; the session
//!   is the cookie `SID`.
//! - **A page** ([`Bmc::visit`]), opened by `/cgi/url_redirect.cgi?url_name=<name>`, gives a CSRF token with
//!   `SmcCsrfInsert ("CSRF_TOKEN", "…")` ([`csrf_of`]), which the page puts into its forms as a hidden field and into
//!   its scripts' requests as the header `CSRF_TOKEN`.
//! - **A script's question** ([`Bmc::post`]), through Prototype 1.5.0's `Ajax.Request`, posted to `/cgi/ipmi.cgi` as
//!   `OP.XML=(0,0)&time_stamp=…` ([`ajax_body`]), answered in XML ([`element`]).
//! - **The BMC's restart** ([`Bmc::reset`]), as Maintenance > Unit Reset does it.
//! - **Redfish** ([`redfish`]), signed in with HTTP Basic, as its clients do, apart from the web interface's session.
//!
//! Every connection takes the BMC only as the login's [`Trust`](crate::tls::Trust) says, before the password goes out.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rustls::ClientConfig;

use crate::time::js_date;

/// Maintenance > Unit Reset, by its page's `url_name`, and what the page posts to: the BMC restarts.
pub const RESET_PAGE: &str = "main_bmcreset";
pub const RESET_CGI: &str = "/cgi/BMCReset.cgi";

/// The BMC's web interface, a login there, and whom to take for the BMC. Its `Debug` shows no password.
pub struct Login {
    /// `https://HOST` or `https://HOST:PORT`, no `/` at its end.
    pub url: String,
    pub user: String,
    password: String,
    pub tls: Arc<ClientConfig>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("url", &self.url)
            .field("user", &self.user)
            .field("password", &"(not shown)")
            .finish()
    }
}

impl Login {
    /// A login at `url`, its last `/` taken away.
    pub fn new(url: &str, user: &str, password: &str, tls: Arc<ClientConfig>) -> Login {
        Login { url: url.trim_end_matches('/').to_string(), user: user.into(), password: password.into(), tls }
    }

    /// The login page's form as it posts it to `/cgi/login.cgi`: its fields `name` and `pwd`.
    pub fn form(&self) -> [(&'static str, &str); 2] {
        [("name", self.user.as_str()), ("pwd", self.password.as_str())]
    }

    /// An HTTP client to the BMC over the login's TLS, that follows no redirect, waiting `within` at most for an answer.
    /// It takes a header folded onto the line before it as RFC 9112 (5.2) lets a client take it, as browsers do: 3.90
    /// folds ` Content-Length: N ` onto `Content-Type` in some of its answers.
    pub fn client(&self, within: Duration) -> Result<reqwest::Client> {
        client(&self.tls, within)
    }
}

/// An HTTP/1.1 client over `tls`, following no redirect, with no proxy, taking folded headers, waiting `within` at most.
pub fn client(tls: &Arc<ClientConfig>, within: Duration) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .use_preconfigured_tls(ClientConfig::clone(tls))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .http1_only()
        .http1_allow_obsolete_multiline_headers_in_responses(true)
        .timeout(within)
        .build()?)
}

/// `text` as JavaScript's `encodeURIComponent` writes it, as the pages' scripts send their parameters.
pub fn encode_uri_component(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// What the pages' scripts post to `/cgi/ipmi.cgi` to ask `op` (`LOCK_UPLOAD_FW.XML`) at Unix time `at`: its parameters
/// `op=(0,0)&time_stamp=…`, as Prototype 1.5.0's `Ajax.Request` encodes them.
pub fn ajax_body(op: &str, at: i64) -> String {
    format!(
        "{}={}&time_stamp={}",
        encode_uri_component(op),
        encode_uri_component("(0,0)"),
        encode_uri_component(&js_date(at))
    )
}

/// The CSRF token `page` gives, by its `SmcCsrfInsert ("CSRF_TOKEN", "…")`. An error for a page with none, as the
/// BMC's page for a session that has ended is.
pub fn csrf_of(page: &str) -> Result<String> {
    let mut found = Vec::new();
    for (at, call) in page.match_indices("SmcCsrfInsert") {
        let rest = page[at + call.len()..].trim_start();
        let Some(rest) =
            rest.strip_prefix('(').map(str::trim_start).and_then(|rest| rest.strip_prefix("\"CSRF_TOKEN\""))
        else {
            continue;
        };
        let Some(rest) =
            rest.trim_start().strip_prefix(',').map(str::trim_start).and_then(|rest| rest.strip_prefix('"'))
        else {
            continue;
        };
        if let Some((token, _)) = rest.split_once('"').filter(|(token, _)| !token.is_empty()) {
            found.push(token.to_string());
        }
    }
    match &found[..] {
        [token] => Ok(token.clone()),
        [] => bail!("the page gives no CSRF token: the BMC's session may have ended"),
        _ => bail!("the page gives {} CSRF tokens, not one", found.len()),
    }
}

/// The attributes of `xml`'s one element `tag`, as `(name, value)`: an error for none, or more than one.
pub fn element(xml: &str, tag: &str) -> Result<Vec<(String, String)>> {
    let open = format!("<{tag}");
    let starts: Vec<usize> = xml
        .match_indices(&open)
        .filter(|(at, _)| xml[at + open.len()..].starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>'))
        .map(|(at, _)| at + open.len())
        .collect();
    let [start] = starts[..] else {
        bail!("the BMC's answer has {} {tag} elements, not one: {xml}", starts.len());
    };
    let end = xml[start..].find('>').ok_or_else(|| anyhow!("the BMC's answer's {tag} doesn't end: {xml}"))?;
    let mut rest = xml[start..start + end].trim_end_matches('/').trim();
    let mut attributes = Vec::new();
    while !rest.is_empty() {
        let (name, after) = rest
            .split_once('=')
            .ok_or_else(|| anyhow!("the BMC's answer's {tag} has an attribute with no value: {xml}"))?;
        let after = after
            .trim_start()
            .strip_prefix('"')
            .ok_or_else(|| anyhow!("the BMC's answer's {tag} has an unquoted attribute: {xml}"))?;
        let (value, after) = after
            .split_once('"')
            .ok_or_else(|| anyhow!("the BMC's answer's {tag} has an attribute that doesn't end: {xml}"))?;
        attributes.push((name.trim().to_string(), value.to_string()));
        rest = after.trim_start();
    }
    Ok(attributes)
}

/// The BMC's Redfish service, `path` under it (`/redfish/v1/Managers/1`) read as JSON, signed in with HTTP Basic as
/// Redfish's clients sign in, with no session of the web interface's. An error for any answer but a success in JSON;
/// none shows the login.
pub async fn redfish(login: &Login, path: &str) -> Result<serde_json::Value> {
    let answer = login
        .client(Duration::from_secs(30))?
        .get(format!("{}{path}", login.url))
        .basic_auth(&login.user, Some(&login.password))
        .header("Accept", "application/json")
        .send()
        .await
        .with_context(|| format!("asking the BMC's Redfish for {path}"))?;
    let status = answer.status();
    let text = answer.text().await?;
    if !status.is_success() {
        bail!("the BMC's Redfish answered {path} with HTTP {status}");
    }
    serde_json::from_str(&text).with_context(|| format!("the BMC's Redfish answered {path} with no JSON"))
}

/// A page's form with one file, as a browser posts it, `boundary` its multipart boundary: the file input `field`,
/// `content` as the file `name`, then `CSRF_TOKEN`, the hidden field the page appends to its form, `token`.
pub fn file_form(boundary: &str, field: &str, name: &str, content: &[u8], token: &str) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"CSRF_TOKEN\"\r\n\r\n{token}\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// A session at the BMC's web interface: its cookie, and the CSRF token and address of the page last opened, which
/// its requests carry as a browser's would.
#[derive(Clone)]
pub struct Bmc {
    url: String,
    sid: String,
    token: String,
    page: String,
    client: reqwest::Client,
}

impl Bmc {
    /// Signs in as the login page does, over the login's TLS.
    pub async fn login(login: &Login) -> Result<Bmc> {
        let client = login.client(Duration::from_secs(60))?;
        let answer = client
            .post(format!("{}/cgi/login.cgi", login.url))
            .header("Referer", format!("{}/", login.url))
            .form(&login.form())
            .send()
            .await
            .context("signing in to the BMC")?;
        let status = answer.status();
        // It first clears SID (`SID=; expires=… 1970`), then sets it.
        let sid = answer
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|cookie| cookie.to_str().ok()?.split(';').next()?.trim().strip_prefix("SID=").map(String::from))
            .find(|sid| !sid.is_empty());
        match sid {
            Some(sid) if status.is_success() => {
                Ok(Bmc { url: login.url.clone(), sid, token: String::new(), page: format!("{}/", login.url), client })
            }
            _ => bail!("the BMC refused {}'s login: HTTP {status}, no session", login.user),
        }
    }

    /// The web interface's address: `https://192.0.2.10`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Opens the page `name` as the menu does: its status and the page. A page it answers with a success gives the
    /// session its CSRF token and address, and is an error without a token; one it answers otherwise changes nothing.
    pub async fn visit(&mut self, name: &str) -> Result<(reqwest::StatusCode, String)> {
        let (url, status, page) = self.get_page(name).await?;
        if status.is_success() {
            self.token = csrf_of(&page).with_context(|| format!("the BMC's page {name}"))?;
            self.page = url;
        }
        Ok((status, page))
    }

    /// Whether the BMC still knows this session, asked for its page `name`: one it knows gets the page, with a CSRF
    /// token, and any other a page that calls `logout_alert`. It keeps its sessions in memory, so one that has restarted
    /// knows none from before (3.90's own answers, in an emulator). The session is left as it was; any other answer is an
    /// error.
    pub async fn known(&self, name: &str) -> Result<bool> {
        let (_, status, page) = self.get_page(name).await?;
        if !status.is_success() {
            bail!("the BMC answered {name} with HTTP {status}");
        }
        match csrf_of(&page) {
            Ok(_) => Ok(true),
            Err(_) if page.contains("logout_alert") => Ok(false),
            Err(error) => Err(error.context(format!("the BMC's page {name}"))),
        }
    }

    /// GETs the page `name` as the menu does, the session left as it was: its address, its status and the page.
    async fn get_page(&self, name: &str) -> Result<(String, reqwest::StatusCode, String)> {
        let url = format!("{}/cgi/url_redirect.cgi?url_name={name}", self.url);
        let answer = self
            .client
            .get(&url)
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .send()
            .await
            .with_context(|| format!("opening the BMC's page {name}"))?;
        let status = answer.status();
        let page = answer.text().await?;
        Ok((url, status, page))
    }

    /// Posts `body` to `path` as the pages' scripts do, through Prototype's `Ajax.Request`, waiting `within` at most
    /// for the whole answer: its status and its body.
    pub async fn post(&self, path: &str, body: String, within: Duration) -> Result<(reqwest::StatusCode, String)> {
        let answer = self
            .client
            .post(format!("{}{path}", self.url))
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-Prototype-Version", "1.5.0")
            .header("Accept", "text/javascript, text/html, application/xml, text/xml, */*")
            .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
            .header("CSRF_TOKEN", &self.token)
            .timeout(within)
            .body(body)
            .send()
            .await
            .with_context(|| format!("asking the BMC's {path}"))?;
        let status = answer.status();
        let text = answer.text().await.with_context(|| format!("reading the BMC's answer from {path}"))?;
        Ok((status, text))
    }

    /// Posts the page's form with one file to `action` as a browser submits it ([`file_form`]: the file input `field`,
    /// `content` as the file `name`, then the page's CSRF token), waiting `within` at most for the whole answer: its
    /// status and its body, a page. Answered with a success, the session's address is then `action`'s, the page's the
    /// browser shows, and its token the answer's, if it gives one.
    pub async fn submit_file(
        &mut self,
        action: &str,
        field: &str,
        name: &str,
        content: &[u8],
        within: Duration,
    ) -> Result<(reqwest::StatusCode, String)> {
        let boundary = format!("----WebKitFormBoundary{}", crate::tls::hex(&random(8)?));
        let url = format!("{}{action}", self.url);
        let answer = self
            .client
            .post(&url)
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .header("Origin", &self.url)
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .timeout(within)
            .body(file_form(&boundary, field, name, content, &self.token))
            .send()
            .await
            .with_context(|| format!("posting the BMC's form to {action}"))?;
        let status = answer.status();
        let page = answer.text().await.with_context(|| format!("reading the BMC's answer from {action}"))?;
        if status.is_success() {
            self.page = url;
            if let Ok(token) = csrf_of(&page) {
                self.token = token;
            }
        }
        Ok((status, page))
    }

    /// GETs the file at `path`, a script or a stylesheet, as the page last opened loads it: its status and its bytes,
    /// whole, as no compression is asked for.
    pub async fn fetch(&self, path: &str) -> Result<(reqwest::StatusCode, Vec<u8>)> {
        let answer = self
            .client
            .get(format!("{}{path}", self.url))
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .send()
            .await
            .with_context(|| format!("asking the BMC for {path}"))?;
        let status = answer.status();
        let bytes = answer.bytes().await.with_context(|| format!("reading the BMC's {path}"))?;
        Ok((status, bytes.to_vec()))
    }

    /// Restarts the BMC as its "Unit Reset" page does, at Unix time `at`: the page opened, `GET /cgi/op.cgi` as its
    /// jQuery asks it, then `POST /cgi/BMCReset.cgi`. The session ends with it; the server carries on. What the BMC
    /// answered, said. An answer cut short, no HTTP answer at all or a server's error, is taken for a restart begun, as
    /// the restart stops the very program that answers: a real BMC sent back a broken answer though it restarted, and
    /// 3.90 in an emulator a 500. What it does next says whether it did. Any other HTTP error is an error.
    pub async fn reset(mut self, at: i64) -> Result<String> {
        let (status, _) = self.visit(RESET_PAGE).await?;
        if !status.is_success() {
            bail!("the BMC answered {RESET_PAGE} with HTTP {status}: not restarted");
        }
        let answer = self
            .client
            .get(format!("{}/cgi/op.cgi", self.url))
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "*/*")
            .header("CSRF_TOKEN", &self.token)
            .send()
            .await
            .context("asking the BMC's /cgi/op.cgi")?;
        // The page doesn't read this answer, and it says nothing: the program refuses a GET and prints nothing, which our
        // web server (webserver/) answers with a 200, and 3.90's own, lighttpd 1.4.32, with a 200 or, if the program is
        // gone before the server sees its output end (mod_cgi's cgi_connection_close), with a 500: once in 16 restarts of
        // 3.90 in an emulator.
        let status = answer.status();
        if !status.is_success() && !status.is_server_error() {
            bail!("the BMC answered /cgi/op.cgi with HTTP {status}: not restarted");
        }
        let body = format!("time_stamp={}", encode_uri_component(&js_date(at)));
        match self.post(RESET_CGI, body, Duration::from_secs(60)).await {
            Ok((status, text)) if status.is_success() => Ok(format!("it answered: {}", text.trim())),
            Ok((status, _)) if status.is_server_error() => Ok(format!(
                "its answer cut short (HTTP {status}), as a BMC's is as it restarts: what it does next says whether it did"
            )),
            Ok((status, _)) => bail!("the BMC answered {RESET_CGI} with HTTP {status}: not restarted"),
            Err(error) => Ok(format!(
                "its answer cut short ({error:#}), as a BMC's is as it restarts: what it does next says whether it did"
            )),
        }
    }

    /// Signs out as the menu's "Logout" does, at Unix time `at`.
    pub async fn logout(self, at: i64) -> Result<()> {
        let url = format!("{}/cgi/logout.cgi?time_stamp={}", self.url, encode_uri_component(&js_date(at)));
        let answer = self
            .client
            .get(url)
            .header("Cookie", format!("SID={}", self.sid))
            .header("Referer", &self.page)
            .send()
            .await?;
        if !answer.status().is_success() {
            bail!("the BMC answered the logout with HTTP {}", answer.status());
        }
        Ok(())
    }
}

/// `count` bytes of the system's randomness.
fn random(count: usize) -> Result<Vec<u8>> {
    use ring::rand::SecureRandom as _;
    let mut bytes = vec![0; count];
    ring::rand::SystemRandom::new().fill(&mut bytes).map_err(|_| anyhow!("the system's randomness failed"))?;
    Ok(bytes)
}
