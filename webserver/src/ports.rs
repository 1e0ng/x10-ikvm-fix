//! `/nv/lighttpd_port.conf`: the ports and the certificate's file, as the BMC's `/etc/init.d/httpd` leaves it. That script
//! changes it with sed, and what it switches off it comments out, so the commented lines say something too: which port
//! HTTPS had. Its functions make these shapes, and anything else is an error:
//!
//! - as it ships, and after `http_https`: `server.port`, then a block `$SERVER["socket"] == ":443" { … }` for IPv4 and one
//!   for `[::]:443`;
//! - `http_only`: every line of both blocks commented out. HTTPS is served all the same, on the port they name, so that
//!   nobody is locked out and no password goes in the clear;
//! - `https_only`: `server.port` is HTTPS's, the first and last line of IPv4's block commented out, so that what is in it
//!   counts for the whole server, and all of IPv6's.
//!
//! The last line includes the redirect from HTTP to HTTPS, or has it commented out. It changes nothing here: plain HTTP
//! is always sent to HTTPS.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

use crate::config::{Wrong, wrong};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ports {
    /// Where HTTPS is served.
    pub https: Vec<SocketAddr>,
    /// The port plain HTTP is sent on from, if the file names one: `https_only` leaves none.
    pub http: Option<u16>,
    /// The certificate's chain and its key.
    pub pem: PathBuf,
}

/// One `$SERVER["socket"]` block: which of its lines are commented out.
struct Block {
    line: usize,
    address: SocketAddr,
    first: bool,
    inner: Vec<bool>,
    last: bool,
    pem: Option<String>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Shape {
    On,
    Off,
    /// Its settings count for the whole server.
    Everywhere,
}

impl Block {
    fn shape(&self) -> Result<Shape, Wrong> {
        let (all, none) = (self.inner.iter().all(|off| *off), !self.inner.iter().any(|off| *off));
        match (self.first, self.last) {
            (false, false) if none => Ok(Shape::On),
            (true, true) if none => Ok(Shape::Everywhere),
            (true, true) if all => Ok(Shape::Off),
            _ => wrong(self.line, "a block that is commented out in part, as the script never leaves one"),
        }
    }
}

/// The text in quotes after `name =`.
fn setting<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.strip_prefix(name)?.trim_start().strip_prefix('=')?.trim().strip_prefix('"')?.strip_suffix('"')
}

/// `:443`, `[::]:443` or an address with its port.
fn address(text: &str) -> Option<SocketAddr> {
    let (host, port) = text.rsplit_once(':')?;
    let port = port.parse().ok().filter(|port| *port != 0)?;
    let host: IpAddr = match host {
        "" => Ipv4Addr::UNSPECIFIED.into(),
        _ => match host.strip_prefix('[').and_then(|host| host.strip_suffix(']')) {
            Some(v6) => v6.parse::<Ipv6Addr>().ok()?.into(),
            None => host.parse::<Ipv4Addr>().ok()?.into(),
        },
    };
    Some(SocketAddr::new(host, port))
}

impl Ports {
    pub fn parse(text: &str) -> Result<Ports, Wrong> {
        let mut port = None;
        let mut blocks: Vec<Block> = Vec::new();
        let mut open: Option<Block> = None;
        for (index, whole) in text.lines().enumerate() {
            let number = index + 1;
            let bare = whole.trim();
            let (off, line) = match bare.strip_prefix('#') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, bare),
            };
            if let Some(block) = &mut open {
                if line == "}" {
                    block.last = off;
                    blocks.extend(open.take());
                    continue;
                }
                let known = [
                    "ssl.engine",
                    "ssl.pemfile",
                    "ssl.cipher-list",
                    "ssl.dh-file",
                    "ssl.use-sslv2",
                    "ssl.use-sslv3",
                    "server.use-ipv6",
                ];
                let Some((name, value)) = known.iter().find_map(|name| Some((*name, setting(line, name)?))) else {
                    if line.is_empty() {
                        continue;
                    }
                    return wrong(number, "a line in a socket's block that isn't a setting of its TLS");
                };
                match name {
                    "ssl.engine" if value != "enable" => return wrong(number, "a socket without TLS"),
                    "ssl.pemfile" => block.pem = Some(value.to_string()),
                    // The ciphers, the versions and the DH parameters are for TLS 1.2 and before, which isn't spoken.
                    _ => {}
                }
                block.inner.push(off);
            } else if let Some(rest) = line.strip_prefix("$SERVER[\"socket\"]") {
                let socket =
                    rest.trim_start().strip_prefix("==").map(str::trim).and_then(|rest| rest.strip_suffix('{'));
                let socket = socket.and_then(|text| address(text.trim().strip_prefix('"')?.strip_suffix('"')?));
                let Some(address) = socket else { return wrong(number, "a socket that isn't an address and a port") };
                open = Some(Block { line: number, address, first: off, inner: Vec::new(), last: false, pem: None });
            } else if off
                || line.is_empty()
                || line.starts_with("include ") && line.ends_with("lighttpd_sslredirect.conf\"")
            {
                // A comment, nothing, or the redirect.
            } else if let Some(value) =
                line.strip_prefix("server.port").and_then(|rest| rest.trim_start().strip_prefix('='))
            {
                match value.trim().parse::<u16>() {
                    Ok(value) if value != 0 && port.replace(value).is_none() => {}
                    _ => return wrong(number, "a server.port that isn't one port"),
                }
            } else {
                return wrong(number, "a line that isn't a port, a socket or the redirect");
            }
        }
        if let Some(block) = open {
            return wrong(block.line, "a socket's block without its end");
        }
        Ports::from_blocks(port, &blocks)
    }

    fn from_blocks(port: Option<u16>, blocks: &[Block]) -> Result<Ports, Wrong> {
        let Some(port) = port else { return wrong(1, "no server.port") };
        let Some(first) = blocks.first() else { return wrong(1, "no socket for HTTPS, on or commented out") };
        let shapes = blocks.iter().map(Block::shape).collect::<Result<Vec<_>, _>>()?;
        let mut pems = blocks.iter().map(|block| block.pem.clone());
        let Some(Some(pem)) = pems.next() else { return wrong(first.line, "a socket without its ssl.pemfile") };
        if pems.any(|other| other.as_ref() != Some(&pem)) {
            return wrong(first.line, "sockets with different certificates");
        }
        if blocks.iter().any(|block| block.address.port() != first.address.port()) {
            return wrong(first.line, "sockets for HTTPS on different ports");
        }
        let everywhere = shapes.contains(&Shape::Everywhere);
        if everywhere && shapes.contains(&Shape::On) || shapes.contains(&Shape::On) && shapes.contains(&Shape::Off) {
            return wrong(first.line, "sockets half switched off, as the script never leaves them");
        }
        let pem = PathBuf::from(pem);
        let mut https: Vec<SocketAddr> = blocks.iter().map(|block| block.address).collect();
        if everywhere {
            // server.port is HTTPS's, and there is no port for plain HTTP.
            for address in &mut https {
                address.set_port(port);
            }
            return Ok(Ports { https, http: None, pem });
        }
        if port == first.address.port() {
            return wrong(first.line, "HTTP and HTTPS on the same port");
        }
        Ok(Ports { https, http: Some(port), pem })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports(http: Option<u16>, https: u16) -> Ports {
        Ports {
            https: vec![format!("0.0.0.0:{https}").parse().unwrap(), format!("[::]:{https}").parse().unwrap()],
            http,
            pem: "/nv/server.pem".into(),
        }
    }

    /// A stand-in for the file as it ships, laid out as that one.
    const SHIPS: &str = r#"
server.port   = 80

$SERVER["socket"] == ":443" {
ssl.engine = "enable"
ssl.pemfile = "/nv/server.pem"
ssl.dh-file = "/dh.pem"
ssl.cipher-list = "some"
ssl.use-sslv3 = "disable"
}

$SERVER["socket"] == "[::]:443" {
ssl.engine = "enable"
ssl.pemfile = "/nv/server.pem"
ssl.dh-file = "/dh.pem"
ssl.cipher-list = "some"
ssl.use-sslv3 = "disable"
}

include "/usr/local/httpd/lighttpd_sslredirect.conf"
"#;

    /// What the script does to the file, which was run in an emulated BMC, by its own shell and sed, with each of its
    /// functions, and one after another: lines commented out, by their numbers from 0, and other ports.
    fn edited(off: &[usize], http: u16, https: u16) -> String {
        assert!(off.iter().all(|at| !SHIPS.lines().nth(*at).unwrap().is_empty()), "{off:?}: an empty line stays one");
        let lines = SHIPS.lines().enumerate().map(|(at, line)| (if off.contains(&at) { "#" } else { "" }, line));
        let text: String = lines.map(|(mark, line)| format!("{mark}{line}\n")).collect();
        text.replace("= 80\n", &format!("= {http}\n")).replace(":443\"", &format!(":{https}\""))
    }

    /// The first and the last line of IPv4's block, what is in it, and all of IPv6's.
    const ENDS: [usize; 2] = [3, 9];
    const WITHIN: [usize; 5] = [4, 5, 6, 7, 8];
    const IPV6: [usize; 7] = [11, 12, 13, 14, 15, 16, 17];

    #[test]
    fn every_shape_the_script_makes_is_read() {
        let read = |text: String| Ports::parse(&text).unwrap_or_else(|error| panic!("{error}:\n{text}"));
        assert_eq!(read(SHIPS.to_string()), ports(Some(80), 443));
        assert_eq!(read(edited(&[19], 80, 443)), ports(Some(80), 443), "the redirect switched off");
        assert_eq!(read(edited(&[], 8080, 8443)), ports(Some(8080), 8443));

        let http_only = [&ENDS[..], &WITHIN, &IPV6].concat();
        assert_eq!(read(edited(&http_only, 80, 443)), ports(Some(80), 443));
        assert_eq!(read(edited(&http_only, 8080, 8443)), ports(Some(8080), 8443));

        // server.port is HTTPS's then, whatever the commented lines say.
        let https_only = [&ENDS[..], &IPV6].concat();
        assert_eq!(read(edited(&https_only, 443, 443)), ports(None, 443));
        assert_eq!(read(edited(&https_only, 8443, 8443)), ports(None, 8443));
        assert_eq!(read(edited(&https_only, 8443, 443)), ports(None, 8443));

        // The script puts one more blank before the `=` each time it writes the port.
        assert_eq!(read(SHIPS.replace("server.port   =", "server.port                  =")), ports(Some(80), 443));
    }

    #[test]
    fn anything_else_is_an_error() {
        for (old, new) in [
            ("server.port   = 80", ""),
            ("server.port   = 80", "server.port = 0"),
            ("server.port   = 80", "server.port = 80\nserver.port = 81"),
            ("server.port   = 80", "server.port = 443"),
            ("server.port   = 80", "server.port = 80 # x"),
            ("\"[::]:443\"", "\"[::]:444\""),
            ("\"[::]:443\" {", "\"[::]:443\""),
            ("\"[::]:443\"", "\"example.com:443\""),
            ("include \"", "include_shell \""),
            ("$SERVER[\"socket\"] == \":443\" {", "#$SERVER[\"socket\"] == \":443\" {"),
            ("include \"/usr/local/httpd/lighttpd_sslredirect.conf\"", "include \"/tmp/other.conf\""),
        ] {
            assert_eq!(SHIPS.matches(old).count(), 1, "{old}");
            assert!(Ports::parse(&SHIPS.replace(old, new)).is_err(), "{new}");
        }
        for text in ["", "server.port = 80\n", "\u{0}\u{0}", "server.port = 80\n$SERVER[\"socket\"] == \":443\" {\n"] {
            assert!(Ports::parse(text).is_err(), "{text:?}");
        }
        assert!(Ports::parse(&SHIPS.replace("ssl.engine = \"enable\"", "ssl.engine = \"disable\"")).is_err());
        assert!(Ports::parse(&SHIPS.replacen("/nv/server.pem", "/nv/other.pem", 1)).is_err());
    }
}
