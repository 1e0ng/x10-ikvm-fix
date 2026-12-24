//! lighttpd's configuration: its language, as far as the BMC's `/usr/local/httpd/lighttpd.conf` uses it, and what this
//! server takes from it. It is strict: a setting, a condition or a rule it doesn't know is an error, never passed over,
//! so `-t` says OK for exactly the configurations this server serves as they are meant.

use std::fmt::{self, Display};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use crate::ports::Ports;

/// What is wrong with a configuration, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrong {
    pub line: usize,
    pub what: String,
}

impl Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

impl std::error::Error for Wrong {}

pub fn wrong<T>(line: usize, what: impl Into<String>) -> Result<T, Wrong> {
    Err(Wrong { line, what: what.into() })
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Text(String),
    Number(i64),
    List(Vec<(Option<String>, Value)>),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    /// A setting's name, or `include`.
    Word(String),
    Text(String),
    Number(i64),
    /// `$HTTP["url"]`, as `HTTP.url`.
    Subject(String),
    Sign(&'static str),
}

const SIGNS: [&str; 13] = ["=>", "==", "=~", "!=", "!~", "+=", "=", "(", ")", "{", "}", ",", "+"];

/// `text` up to its closing quote, `\"` being a quote in it, and how many bytes that was with both quotes.
fn quoted(text: &str, line: usize) -> Result<(String, usize), Wrong> {
    let mut value = String::new();
    let mut letters = text.char_indices().skip(1).peekable();
    while let Some((at, letter)) = letters.next() {
        match letter {
            '"' => return Ok((value, at + 1)),
            '\\' if letters.peek().is_some_and(|next| next.1 == '"') => {
                letters.next();
                value.push('"');
            }
            _ => value.push(letter),
        }
    }
    wrong(line, "a text without its closing quote")
}

fn tokens(text: &str) -> Result<Vec<(usize, Token)>, Wrong> {
    let mut tokens = Vec::new();
    for (index, whole) in text.lines().enumerate() {
        let line = index + 1;
        let mut rest = whole.trim_start();
        while let Some(first) = rest.chars().next() {
            let word = |text: &str| {
                text.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(text.len())
            };
            let (token, used) = if first == '#' {
                break;
            } else if first == '"' {
                let (value, used) = quoted(rest, line)?;
                (Token::Text(value), used)
            } else if first == '$' {
                let name = word(&rest[1..]);
                let open = &rest[1 + name..];
                let Some(field) = open.strip_prefix('[').filter(|field| field.starts_with('"')) else {
                    return wrong(line, "a condition that isn't $NAME[\"field\"]");
                };
                let (field, used) = quoted(field, line)?;
                if !open[1 + used..].starts_with(']') {
                    return wrong(line, "a condition that isn't $NAME[\"field\"]");
                }
                (Token::Subject(format!("{}.{field}", &rest[1..1 + name])), 1 + name + 1 + used + 1)
            } else if first.is_ascii_digit() {
                let used = word(rest);
                let Ok(number) = rest[..used].parse() else { return wrong(line, "a number that isn't one") };
                (Token::Number(number), used)
            } else if first.is_ascii_alphabetic() {
                let used = word(rest);
                (Token::Word(rest[..used].to_string()), used)
            } else if let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
                (Token::Sign(sign), sign.len())
            } else {
                return wrong(line, format!("the sign {first:?}, which this server doesn't know"));
            };
            tokens.push((line, token));
            rest = rest[used..].trim_start();
        }
    }
    Ok(tokens)
}

/// When a block of the configuration holds. Its patterns are those of the BMC's file: a text the URL begins with, and one
/// the query holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Condition {
    Scheme(String),
    UrlBegins(String),
    QueryHas(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Test {
    condition: Condition,
    holds: bool,
}

impl Test {
    fn new(line: usize, subject: &str, sign: &str, against: &str) -> Result<Test, Wrong> {
        let literal = |pattern: &str| {
            pattern.chars().all(|c| c.is_ascii_alphanumeric() || "/_-".contains(c)) && !pattern.is_empty()
        };
        let condition = match (subject, sign) {
            ("HTTP.scheme", "==" | "!=") => Condition::Scheme(against.to_string()),
            ("HTTP.url", "=~" | "!~") if against.strip_prefix('^').is_some_and(literal) => {
                Condition::UrlBegins(against[1..].to_string())
            }
            ("HTTP.querystring", "=~" | "!~") if literal(against) => Condition::QueryHas(against.to_string()),
            _ => {
                return wrong(
                    line,
                    format!("the condition ${subject} {sign} {against:?}, which this server doesn't know"),
                );
            }
        };
        Ok(Test { condition, holds: sign.starts_with('=') })
    }

    fn passes(&self, url: &[u8], query: &[u8]) -> bool {
        self.holds
            == match &self.condition {
                Condition::Scheme(scheme) => scheme == "https",
                Condition::UrlBegins(start) => url.starts_with(start.as_bytes()),
                Condition::QueryHas(text) => crate::text::find(query, text.as_bytes()).is_some(),
            }
    }
}

/// The headers of a block of the configuration, every one it sends, those it took over from the block around it first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeaderBlock {
    tests: Vec<Test>,
    headers: Vec<(String, String)>,
    /// Whether the block says anything about headers itself. One that doesn't changes nothing.
    own: bool,
}

/// What this server serves, from the configuration.
#[derive(Debug, Clone)]
pub struct Site {
    /// `/web/`, always with its last slash.
    pub root: String,
    pub error_log: PathBuf,
    pub index_files: Vec<String>,
    /// Endings and their types, in the configuration's order: the first that fits a name counts.
    pub mime_types: Vec<(String, String)>,
    header_blocks: Vec<HeaderBlock>,
    /// Endings never served as files.
    pub excluded: Vec<String>,
    /// Endings run as CGI programs, each with the program that runs it, or nothing where it runs itself.
    pub cgi: Vec<(String, String)>,
    /// Endings the FastCGI program answers.
    pub fastcgi: Vec<String>,
    /// Its unix socket, as mod_fastcgi names the one of its first process: the configuration's name, then `-0`.
    pub fastcgi_socket: PathBuf,
    pub fastcgi_program: PathBuf,
    /// The console server's address.
    pub console: SocketAddr,
    pub ports: Ports,
}

/// The modules whose part this server takes. mod_access denies `/redfish/` over plain HTTP, where nothing is served, and
/// mod_redirect sends plain HTTP to HTTPS, which this server always does.
const MODULES: [&str; 7] =
    ["mod_rewrite", "mod_redirect", "mod_access", "mod_setenv", "mod_fastcgi", "mod_cgi", "mod_websocket"];

/// The one rewrite rule of the BMC's file, which [`crate::uri::rewrite`] is.
const REWRITE: (&str, &str) = ("^((/redfish)|(/redfish/.+[^/]))$", "$1/");

struct Reader<'a> {
    tokens: &'a [(usize, Token)],
    line: usize,
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Option<&'a Token> {
        let ((line, token), rest) = self.tokens.split_first()?;
        (self.tokens, self.line) = (rest, *line);
        Some(token)
    }

    fn sign(&mut self, sign: &str) -> Result<(), Wrong> {
        if self.takes(sign) { Ok(()) } else { wrong(self.line, format!("no {sign:?} where one has to be")) }
    }

    fn takes(&mut self, sign: &str) -> bool {
        let there = matches!(self.tokens.first(), Some((_, Token::Sign(next))) if *next == sign);
        if there {
            self.next();
        }
        there
    }

    fn text(&mut self) -> Result<String, Wrong> {
        match self.next() {
            Some(Token::Text(text)) => Ok(text.clone()),
            _ => wrong(self.line, "no text in quotes where one has to be"),
        }
    }

    fn value(&mut self) -> Result<Value, Wrong> {
        match self.next() {
            Some(Token::Text(text)) => Ok(Value::Text(text.clone())),
            Some(Token::Number(number)) => Ok(Value::Number(*number)),
            Some(Token::Sign("(")) => {
                let mut list = Vec::new();
                while !self.takes(")") {
                    let first = self.value()?;
                    if self.takes("=>") {
                        let Value::Text(key) = first else { return wrong(self.line, "a list's key that isn't a text") };
                        list.push((Some(key), self.value()?));
                    } else {
                        list.push((None, first));
                    }
                    if !self.takes(",") {
                        self.sign(")")?;
                        break;
                    }
                }
                Ok(Value::List(list))
            }
            _ => wrong(self.line, "no value where one has to be"),
        }
    }
}

impl Value {
    fn text(self, line: usize) -> Result<String, Wrong> {
        if let Value::Text(text) = self { Ok(text) } else { wrong(line, "a text was expected") }
    }

    fn list(self, line: usize) -> Result<Vec<(Option<String>, Value)>, Wrong> {
        if let Value::List(list) = self { Ok(list) } else { wrong(line, "a list was expected") }
    }

    /// A list of texts without keys.
    fn texts(self, line: usize) -> Result<Vec<String>, Wrong> {
        self.list(line)?
            .into_iter()
            .map(
                |(key, value)| {
                    if key.is_none() { value.text(line) } else { wrong(line, "a list of texts has no keys") }
                },
            )
            .collect()
    }

    /// A list of texts, each with its key.
    fn pairs(self, line: usize) -> Result<Vec<(String, String)>, Wrong> {
        self.list(line)?
            .into_iter()
            .map(|(key, value)| match key {
                Some(key) => Ok((key, value.text(line)?)),
                None => wrong(line, "each of this list's texts needs its key"),
            })
            .collect()
    }

    /// The one entry of a list that has one, and has to be named `name`: a list again, whose entries [`field`] takes.
    fn only(self, name: &str, line: usize) -> Result<Value, Wrong> {
        match <[_; 1]>::try_from(self.list(line)?) {
            Ok([(Some(key), value)]) if key == name => Ok(value),
            _ => wrong(line, format!("this server knows one entry here, {name:?}")),
        }
    }
}

/// Takes the entry `name` out of `list`.
fn field(list: &mut Vec<(Option<String>, Value)>, name: &str, line: usize) -> Result<Value, Wrong> {
    match list.iter().position(|(key, _)| key.as_deref() == Some(name)) {
        Some(at) => Ok(list.remove(at).1),
        None => wrong(line, format!("{name:?} is missing")),
    }
}

/// An error for entries of `list` that nobody asked for.
fn no_more(list: &[(Option<String>, Value)], line: usize) -> Result<(), Wrong> {
    match list.first() {
        Some((key, _)) => wrong(line, format!("{key:?}, which this server doesn't know")),
        None => Ok(()),
    }
}

#[derive(Default)]
struct Draft {
    root: Option<String>,
    error_log: Option<String>,
    index_files: Vec<String>,
    mime_types: Vec<(String, String)>,
    header_blocks: Vec<HeaderBlock>,
    excluded: Vec<String>,
    cgi: Vec<(String, String)>,
    fastcgi: Vec<String>,
    fastcgi_server: Option<(String, String)>,
    console: Option<SocketAddr>,
    rewrites: bool,
    ports: Option<PathBuf>,
}

impl Draft {
    /// The settings up to the end, or to the `}` of a block whose conditions are `tests` and which begins with the
    /// headers `inherited`.
    fn block(&mut self, reader: &mut Reader, tests: &[Test], inherited: &[(String, String)]) -> Result<(), Wrong> {
        let place = self.header_blocks.len();
        self.header_blocks.push(HeaderBlock {
            tests: tests.to_vec(),
            headers: inherited.to_vec(),
            own: tests.is_empty(),
        });
        loop {
            match reader.next() {
                None if tests.is_empty() => return Ok(()),
                Some(Token::Sign("}")) if !tests.is_empty() => return Ok(()),
                Some(Token::Subject(subject)) => {
                    let line = reader.line;
                    let Some(Token::Sign(sign)) = reader.next() else {
                        return wrong(line, "a condition without its sign");
                    };
                    let test = Test::new(line, subject, sign, &reader.text()?)?;
                    reader.sign("{")?;
                    if test == (Test { condition: Condition::Scheme("http".to_string()), holds: true }) {
                        // What plain HTTP is to serve: this server serves nothing there, whatever it says.
                        self.passed_over(reader)?;
                        continue;
                    }
                    let headers = self.header_blocks[place].headers.clone();
                    self.block(reader, &[tests, &[test]].concat(), &headers)?;
                }
                Some(Token::Word(word)) if word == "include" => {
                    let path = reader.text()?;
                    if !tests.is_empty() || self.ports.replace(PathBuf::from(path)).is_some() {
                        return wrong(reader.line, "this server knows one include, the file with the ports");
                    }
                }
                Some(Token::Word(name)) => {
                    let line = reader.line;
                    let adds = reader.takes("+=");
                    if !adds {
                        reader.sign("=")?;
                    }
                    let value = reader.value()?;
                    if name == "setenv.add-response-header" {
                        self.header_blocks[place].own = true;
                        let headers = &mut self.header_blocks[place].headers;
                        if !adds {
                            headers.clear();
                        }
                        headers.extend(value.pairs(line)?);
                    } else if adds || !tests.is_empty() {
                        return wrong(line, format!("{name} in this place, which this server doesn't know"));
                    } else {
                        self.setting(name, value, line)?;
                    }
                }
                _ => return wrong(reader.line, "neither a setting nor a condition"),
            }
        }
    }

    fn passed_over(&mut self, reader: &mut Reader) -> Result<(), Wrong> {
        let mut depth = 1;
        while depth > 0 {
            match reader.next() {
                Some(Token::Sign("{")) => depth += 1,
                Some(Token::Sign("}")) => depth -= 1,
                Some(_) => {}
                None => return wrong(reader.line, "a block without its end"),
            }
        }
        Ok(())
    }

    fn setting(&mut self, name: &str, value: Value, line: usize) -> Result<(), Wrong> {
        match name {
            "server.modules" => {
                if let Some(module) = value.texts(line)?.iter().find(|module| !MODULES.contains(&module.as_str())) {
                    return wrong(line, format!("the module {module}, which this server doesn't know"));
                }
            }
            "server.document-root" => self.root = Some(value.text(line)?),
            "server.errorlog" => self.error_log = Some(value.text(line)?),
            "index-file.names" => self.index_files = value.texts(line)?,
            "mimetype.assign" => self.mime_types = value.pairs(line)?,
            "static-file.exclude-extensions" => self.excluded = value.texts(line)?,
            "cgi.assign" => self.cgi = value.pairs(line)?,
            "server.tag" => {
                if !value.text(line)?.is_empty() {
                    return wrong(line, "a server.tag: this server never says what it is");
                }
            }
            // On or off, this server listens for IPv6 where the file with the ports says so.
            "server.use-ipv6" => drop(value.text(line)?),
            "fastcgi.map-extensions" => {
                for (ending, to) in value.pairs(line)? {
                    if to != ".fcgi" {
                        return wrong(line, format!("{ending} mapped to {to}, which this server doesn't know"));
                    }
                    self.fastcgi.push(ending);
                }
            }
            "fastcgi.server" => {
                let mut one = value.only(".fcgi", line)?.only("fastcgi.handler", line)?.list(line)?;
                let socket = field(&mut one, "socket", line)?.text(line)?;
                let program = field(&mut one, "bin-path", line)?.text(line)?;
                if field(&mut one, "check-local", line)? != Value::Text("disable".to_string())
                    || field(&mut one, "max-procs", line)? != Value::Number(1)
                {
                    return wrong(line, "this server runs one FastCGI program, for files that needn't be there");
                }
                no_more(&one, line)?;
                self.fastcgi_server = Some((socket, program));
            }
            "websocket.server" => {
                let mut one = value.only("/", line)?.list(line)?;
                let host = field(&mut one, "host", line)?.text(line)?;
                let port = match field(&mut one, "port", line)? {
                    Value::Number(port) => u16::try_from(port).ok(),
                    _ => None,
                };
                let binary = (Value::Text("tcp".to_string()), Value::Text("binary".to_string()));
                if (field(&mut one, "proto", line)?, field(&mut one, "type", line)?) != binary {
                    return wrong(line, "this server tunnels WebSockets to TCP, and as binary frames");
                }
                no_more(&one, line)?;
                match (host.parse::<IpAddr>(), port) {
                    (Ok(host), Some(port)) => self.console = Some(SocketAddr::new(host, port)),
                    _ => return wrong(line, "a console server that isn't an address and a port"),
                }
            }
            "url.rewrite-once" => {
                let rules = value.pairs(line)?;
                if rules != [(REWRITE.0.to_string(), REWRITE.1.to_string())] {
                    return wrong(line, "a rewrite rule this server doesn't know");
                }
                self.rewrites = true;
            }
            _ => return wrong(line, format!("the setting {name}, which this server doesn't know")),
        }
        Ok(())
    }
}

impl Site {
    /// `text`, the configuration, which includes the file with the ports, read by `read`.
    pub fn parse(text: &str, read: impl FnOnce(&Path) -> Result<Ports, String>) -> Result<Site, String> {
        let tokens = tokens(text).map_err(|error| error.to_string())?;
        let mut draft = Draft::default();
        draft.block(&mut Reader { tokens: &tokens, line: 1 }, &[], &[]).map_err(|error| error.to_string())?;
        let missing = |what: &str| format!("it doesn't say {what}");
        let mut root = draft.root.ok_or_else(|| missing("server.document-root"))?;
        if !root.ends_with('/') {
            root.push('/');
        }
        let (socket, program) = draft.fastcgi_server.ok_or_else(|| missing("fastcgi.server"))?;
        let mut fastcgi = draft.fastcgi;
        fastcgi.push(".fcgi".to_string());
        if !draft.rewrites {
            return Err(missing("url.rewrite-once"));
        }
        Ok(Site {
            root,
            error_log: draft.error_log.ok_or_else(|| missing("server.errorlog"))?.into(),
            index_files: draft.index_files,
            mime_types: draft.mime_types,
            header_blocks: draft.header_blocks,
            excluded: draft.excluded,
            cgi: draft.cgi,
            fastcgi,
            fastcgi_socket: format!("{socket}-0").into(),
            fastcgi_program: program.into(),
            console: draft.console.ok_or_else(|| missing("websocket.server"))?,
            ports: read(&draft.ports.ok_or_else(|| missing("include with the file of the ports"))?)?,
        })
    }

    /// The configuration in the file `path`.
    pub fn load(path: &Path) -> Result<Site, String> {
        let read = |path: &Path| std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()));
        Site::parse(&read(path)?, |ports| {
            Ports::parse(&read(ports)?).map_err(|error| format!("{}: {error}", ports.display()))
        })
        .map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The headers the configuration adds to the answer for `url`, asked over HTTPS: those of the last block that holds,
    /// as mod_setenv takes them.
    pub fn headers(&self, url: &[u8], query: &[u8]) -> &[(String, String)] {
        let holds = |block: &&HeaderBlock| block.own && block.tests.iter().all(|test| test.passes(url, query));
        self.header_blocks.iter().rfind(holds).map_or(&[], |block| &block.headers)
    }

    /// The type of the file `name`: the first ending of the configuration's that fits, whatever its letters' case.
    pub fn mime_type(&self, name: &[u8]) -> Option<&str> {
        let fits = |ending: &str| {
            name.len() >= ending.len() && name[name.len() - ending.len()..].eq_ignore_ascii_case(ending.as_bytes())
        };
        self.mime_types.iter().find(|(ending, _)| fits(ending)).map(|(_, kind)| kind.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Ports;

    /// A stand-in for the firmware's own, with every kind of line that one has.
    const FIRMWARE: &str = include_str!("../tests/fixtures/lighttpd.conf");
    const PORTS: &str = "server.port = 80\n$SERVER[\"socket\"] == \":443\" {\nssl.pemfile = \"/nv/server.pem\"\n}\n";

    fn parsed(text: &str) -> Result<Site, String> {
        Site::parse(text, |path| {
            assert_eq!(path, Path::new("/nv/lighttpd_port.conf"));
            Ports::parse(PORTS).map_err(|error| error.to_string())
        })
    }

    #[test]
    fn the_firmware_s_configuration_is_understood() {
        let site = parsed(FIRMWARE).unwrap();
        assert_eq!(site.root, "/web/");
        assert_eq!(site.index_files, ["cgi/login_oem.cgi", "cgi/url_redirect.cgi", "index.cgi", "index.fcgi"]);
        assert_eq!(site.cgi.first(), Some(&(".pl".to_string(), "/web/perl".to_string())));
        assert_eq!(site.cgi.len(), 5);
        assert_eq!(site.fastcgi.len(), 4);
        assert_eq!(site.fastcgi_socket, Path::new("/tmp/fcgi.socket-0"));
        assert_eq!(site.fastcgi_program, Path::new("/bin/index.fcgi"));
        assert_eq!(site.console, "[::1]:63630".parse().unwrap());
        assert_eq!(site.mime_type(b"/web/js/utils.js"), Some("text/javascript"));
        assert_eq!(site.mime_type(b"/web/a.tar.gz"), Some("application/x-gzip"), "the first that fits, as lighttpd");
        assert_eq!(site.mime_type(b"/web/A.HTML"), Some("text/html"));
        assert_eq!(site.mime_type(b"/web/sol.unknown"), Some("application/octet-stream"));
    }

    #[test]
    fn the_headers_are_those_of_the_last_block_that_holds() {
        let site = parsed(FIRMWARE).unwrap();
        let names = |url: &str, query: &str| {
            site.headers(url.as_bytes(), query.as_bytes()).iter().map(|(name, _)| name.clone()).collect::<Vec<_>>()
        };
        let plain = ["Strict-Transport-Security", "X-XSS-Protection", "X-Frame-Options", "X-Content-Type-Options"];
        assert_eq!(names("/js/utils.js", ""), plain);
        assert_eq!(names("/cgi/CapturePreview.cgi", "Snapshot=1"), plain[..3]);
        assert_eq!(names("/redfish/v1/", ""), [&plain[..], &["OData-Version"]].concat());
        assert_eq!(names("/redfish/v1/", "Snapshot"), [&plain[..], &["OData-Version"]].concat());
    }

    #[test]
    fn what_it_doesn_t_know_is_an_error() {
        for (old, new) in [
            ("\"mod_cgi\"", "\"mod_auth\""),
            ("server.tag = \"\"", "server.tag = \"x\""),
            ("\"$1/\"", "\"$1/x\""),
            ("\"^/redfish/\" {\n    setenv", "\"^/(redfish|restapi)/\" {\n    setenv"),
            ("\"max-procs\" => 1", "\"max-procs\" => 2"),
            ("\"type\" => \"binary\"", "\"type\" => \"text\""),
            ("server.use-ipv6 = \"enable\"", "server.use-ipv6 = \"enable\"\nserver.max-fds = 9"),
            ("include \"/nv/lighttpd_port.conf\"", ""),
            ("server.document-root = \"/web/\"", ""),
            ("\"/bin/index.fcgi\"", "\"/bin/index.fcgi"),
        ] {
            assert_eq!(FIRMWARE.matches(old).count(), 1, "{old}");
            let error = parsed(&FIRMWARE.replace(old, new)).expect_err(new);
            assert!(!error.is_empty());
        }
    }
}
