//! An answer's head and lighttpd's own page for an error.

use crate::text::{http_date, unix_now};

/// The words lighttpd 1.4.32 puts after a status, some of them its own.
pub fn status_name(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-status",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        306 => "(Unused)",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Request Entity Too Large",
        414 => "Request-URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Requested Range Not Satisfiable",
        417 => "Expectation Failed",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        426 => "Upgrade Required",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Not Available",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        507 => "Insufficient Storage",
        _ => "",
    }
}

/// An answer's header fields, in their order. Two with the same name are two lines, the second right after the first and
/// under the first's spelling, as lighttpd writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(Vec<u8>, Vec<u8>)>);

impl Headers {
    pub fn of(fields: &[(String, String)]) -> Headers {
        Headers(fields.iter().map(|(name, value)| (name.clone().into_bytes(), value.clone().into_bytes())).collect())
    }

    fn last(&self, name: &[u8]) -> Option<usize> {
        self.0.iter().rposition(|(key, _)| key.eq_ignore_ascii_case(name))
    }

    pub fn has(&self, name: &str) -> bool {
        self.last(name.as_bytes()).is_some()
    }

    pub fn add(&mut self, name: &[u8], value: &[u8]) {
        match self.last(name) {
            Some(at) => {
                let name = self.0[at].0.clone();
                self.0.insert(at + 1, (name, value.to_vec()));
            }
            None => self.0.push((name.to_vec(), value.to_vec())),
        }
    }

    /// Sets the field `name`, in the place it had if it was there.
    pub fn set(&mut self, name: &str, value: &str) {
        match self.0.iter().position(|(key, _)| key.eq_ignore_ascii_case(name.as_bytes())) {
            Some(at) => {
                self.0[at].1 = value.as_bytes().to_vec();
                let mut index = 0;
                self.0.retain(|(key, _)| {
                    index += 1;
                    index - 1 <= at || !key.eq_ignore_ascii_case(name.as_bytes())
                });
            }
            None => self.0.push((name.as_bytes().to_vec(), value.as_bytes().to_vec())),
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.0.retain(|(key, _)| !key.eq_ignore_ascii_case(name.as_bytes()));
    }
}

/// The head of an answer: its status, its fields, whether the connection goes on, and the date.
pub fn head(http11: bool, status: u16, mut headers: Headers, keep_alive: bool) -> Vec<u8> {
    if !http11 || !keep_alive {
        headers.set("Connection", if keep_alive { "keep-alive" } else { "close" });
    }
    let version = if http11 { "HTTP/1.1" } else { "HTTP/1.0" };
    let mut head = format!("{version} {status} {}\r\n", status_name(status)).into_bytes();
    if !headers.has("Date") {
        headers.set("Date", &http_date(unix_now()));
    }
    for (name, value) in &headers.0 {
        head.extend_from_slice(name);
        head.extend_from_slice(b": ");
        head.extend_from_slice(value);
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    head
}

/// lighttpd's page for an error.
pub fn error_page(status: u16) -> String {
    let title = format!("{status} - {}", status_name(status));
    format!(
        "<?xml version=\"1.0\" encoding=\"iso-8859-1\"?>\n\
         <!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\"\n         \
         \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"en\" lang=\"en\">\n \
         <head>\n  <title>{title}</title>\n </head>\n <body>\n  <h1>{title}</h1>\n </body>\n</html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_field_of_a_name_follows_the_first() {
        let mut headers = Headers::of(&[("X-A".into(), "1".into()), ("X-B".into(), "2".into())]);
        headers.add(b"x-a", b"3");
        headers.add(b"X-C", b"4");
        let text = String::from_utf8(head(true, 429, headers.clone(), true)).unwrap();
        assert!(text.starts_with("HTTP/1.1 429 \r\nX-A: 1\r\nX-A: 3\r\nX-B: 2\r\nX-C: 4\r\nDate: "), "{text}");
        headers.set("X-A", "5");
        headers.remove("x-b");
        let text = String::from_utf8(head(false, 200, headers, true)).unwrap();
        assert!(text.starts_with("HTTP/1.0 200 OK\r\nX-A: 5\r\nX-C: 4\r\nConnection: keep-alive\r\nDate: "), "{text}");
    }

    #[test]
    fn the_error_page_is_lighttpd_s() {
        // 345 bytes is what the firmware's lighttpd sends for a 404, and 349 for a 400.
        assert_eq!((error_page(404).len(), error_page(400).len()), (345, 349));
    }
}
