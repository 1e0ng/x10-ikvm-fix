//! What a request's address means: its path decoded and tidied, the one rewrite of the configuration, and its host.

/// `text` with each `%XX` as the byte it is, as lighttpd's buffer_urldecode_path has it: a control character, a zero
/// byte among them, becomes `_`, and a `%` that isn't followed by two hex digits stays.
fn decoded(text: &[u8]) -> Vec<u8> {
    let digit = |at: usize| text.get(at).and_then(|byte| (*byte as char).to_digit(16));
    let mut bytes = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        match (text[at], digit(at + 1), digit(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                let byte = (high << 4 | low) as u8;
                bytes.push(if byte.is_ascii_control() { b'_' } else { byte });
                at += 3;
            }
            (byte, ..) => {
                bytes.push(byte);
                at += 1;
            }
        }
    }
    bytes
}

/// The path `raw` names, decoded, with `//`, `/./` and `/../` taken out of it, as lighttpd's buffer_path_simplify does:
/// it always begins with `/` and can't climb above it.
pub fn path(raw: &[u8]) -> Vec<u8> {
    let decoded = decoded(raw);
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut last: &[u8] = b"";
    for part in decoded.trim_ascii_start().split(|byte| *byte == b'/') {
        last = part;
        match part {
            b"" | b"." => {}
            b".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let mut path = Vec::with_capacity(decoded.len() + 1);
    for part in &parts {
        path.push(b'/');
        path.extend_from_slice(part);
    }
    if path.is_empty() || matches!(last, b"" | b"." | b"..") {
        path.push(b'/');
    }
    path
}

/// The configuration's `url.rewrite-once`, `^((/redfish)|(/redfish/.+[^/]))$` to `$1/`: a Redfish address gets the slash
/// at its end that finds its folder. As in lighttpd it looks at the whole address, its query too.
pub fn rewrite(uri: &[u8]) -> Option<Vec<u8>> {
    let deeper = uri.strip_prefix(b"/redfish/").is_some_and(|rest| rest.len() >= 2 && rest.last() != Some(&b'/'));
    (uri == b"/redfish" || deeper).then(|| [uri, b"/"].concat())
}

/// `host`, a request's Host, as lighttpd's request_check_hostname takes one, without the dot a name may end in: a name,
/// an IPv4 address or an IPv6 one in brackets, and a port or none. Nothing for anything else.
pub fn host(host: &[u8]) -> Option<Vec<u8>> {
    let host = std::str::from_utf8(host).ok()?;
    let port_sound = |port: &str| port.bytes().all(|byte| byte.is_ascii_digit());
    if let Some(rest) = host.strip_prefix('[') {
        let (address, port) = rest.split_once(']')?;
        let sound = address.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.');
        let few = address.bytes().filter(|byte| *byte == b':').count() <= 7;
        let port = port.is_empty() || port.strip_prefix(':').is_some_and(port_sound);
        return (sound && few && port).then(|| host.as_bytes().to_vec());
    }
    let (name, port) = match host.split_once(':') {
        Some((name, port)) if port_sound(port) => (name, format!(":{port}")),
        Some(_) => return None,
        None => (host, String::new()),
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    let labels: Vec<&str> = name.split('.').collect();
    let label_sound = |label: &&str| {
        label.starts_with(|c: char| c.is_ascii_alphanumeric())
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let digits = |label: &str| label.bytes().all(|byte| byte.is_ascii_digit());
    let address = labels.len() > 1 && labels.last().is_some_and(|label| digits(label));
    let sound =
        labels.iter().all(label_sound) && (!address || labels.len() == 4 && labels.iter().all(|label| digits(label)));
    sound.then(|| format!("{name}{port}").into_bytes())
}

/// `host` without its port.
pub fn without_port(host: &[u8]) -> &[u8] {
    let end = if host.starts_with(b"[") {
        host.iter().position(|byte| *byte == b']').map(|at| at + 1)
    } else {
        host.iter().position(|byte| *byte == b':')
    };
    &host[..end.unwrap_or(host.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_decoded_and_can_t_climb_out() {
        for (raw, path_of) in [
            ("/", "/"),
            ("/js/utils.js", "/js/utils.js"),
            ("", "/"),
            ("js", "/js"),
            ("//js///a", "/js/a"),
            ("/a/./b/", "/a/b/"),
            ("/a/.", "/a/"),
            ("/a/b/..", "/a/"),
            ("/a/../../../etc/passwd", "/etc/passwd"),
            ("/%2e%2e/%2e%2e/etc/passwd", "/etc/passwd"),
            ("/a%2f..%2f..%2fetc", "/etc"),
            ("/..", "/"),
            ("/...", "/..."),
            ("/a%00b%0d%0a%7f", "/a_b___"),
            ("/a%zz%4", "/a%zz%4"),
            ("/%252e%252e/x", "/%2e%2e/x"),
            ("/..\\..\\etc", "/..\\..\\etc"),
            ("/%E5%A5%BD", "/好"),
        ] {
            assert_eq!(String::from_utf8(path(raw.as_bytes())).unwrap(), path_of, "{raw}");
        }
    }

    #[test]
    fn a_redfish_address_gets_its_slash() {
        for (uri, rewritten) in [
            ("/redfish", Some("/redfish/")),
            ("/redfish/", None),
            ("/redfish/v1", Some("/redfish/v1/")),
            ("/redfish/v1/", None),
            ("/redfish/v", None),
            ("/redfish/v1/Systems/1?$select=Id", Some("/redfish/v1/Systems/1?$select=Id/")),
            ("/redfishes", None),
            ("/cgi/login.cgi", None),
        ] {
            assert_eq!(
                rewrite(uri.as_bytes()).map(|uri| String::from_utf8(uri).unwrap()).as_deref(),
                rewritten,
                "{uri}"
            );
        }
    }

    #[test]
    fn a_host_is_a_name_or_an_address() {
        for (given, taken) in [
            ("bmc.lan.example.com", Some("bmc.lan.example.com")),
            ("ipmi.example.:443", Some("ipmi.example:443")),
            ("bmc", Some("bmc")),
            ("192.0.2.3:8443", Some("192.0.2.3:8443")),
            ("[fe80::1]:443", Some("[fe80::1]:443")),
            ("[::1]", Some("[::1]")),
            ("127.0.0.1", Some("127.0.0.1")),
            ("1.2.3", None),
            ("", None),
            (":80", None),
            (".", None),
            ("a..b", None),
            ("-a.example", None),
            ("a_b.example", None),
            ("a.example:x", None),
            ("a.example/evil", None),
            ("[::1", None),
            ("[::1]x", None),
            ("[1:2:3:4:5:6:7:8:9]", None),
            ("a b", None),
        ] {
            assert_eq!(
                host(given.as_bytes()).map(|host| String::from_utf8(host).unwrap()).as_deref(),
                taken,
                "{given}"
            );
        }
        for (whole, bare) in [("a.example:443", "a.example"), ("a", "a"), ("[::1]:443", "[::1]"), ("[::1]", "[::1]")] {
            assert_eq!(without_port(whole.as_bytes()), bare.as_bytes());
        }
    }
}
