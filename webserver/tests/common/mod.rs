//! An HTTP client for this crate's tests, which shows an answer as it came: a real one mends too much.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned};

/// Takes any certificate: the servers under test are on this computer, with a certificate of these tests' own.
#[derive(Debug)]
struct Anyone(Arc<CryptoProvider>);

impl ServerCertVerifier for Anyone {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2, which nothing here speaks".to_string()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, certificate, signature, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// How a client of the tests speaks TLS.
pub fn tls() -> Arc<ClientConfig> {
    let provider = Arc::new(ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anyone(provider)))
        .with_no_client_auth();
    Arc::new(config)
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// A connection to a server.
pub struct Connection {
    stream: Box<dyn Stream>,
    input: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    /// In the order they came, their names as they came.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Connection {
    /// Connects to `address`, over TLS as `tls` says or in the clear.
    pub fn open(address: SocketAddr, tls: Option<&Arc<ClientConfig>>) -> std::io::Result<Connection> {
        let socket = TcpStream::connect(address)?;
        socket.set_nodelay(true)?;
        // Far more than anything here takes, so that a busy machine fails no test, and a hang does.
        socket.set_read_timeout(Some(Duration::from_secs(120)))?;
        let stream: Box<dyn Stream> = match tls {
            Some(config) => {
                let name = ServerName::from(address.ip());
                let tls = ClientConnection::new(config.clone(), name).map_err(std::io::Error::other)?;
                let mut stream = StreamOwned::new(tls, socket);
                while stream.conn.is_handshaking() {
                    stream.conn.complete_io(&mut stream.sock)?;
                }
                Box::new(stream)
            }
            None => Box::new(socket),
        };
        Ok(Connection { stream, input: Vec::new() })
    }

    pub fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes)?;
        self.stream.flush()
    }

    /// Reads on: whether there was more.
    fn more(&mut self) -> std::io::Result<bool> {
        let mut piece = [0; 16 * 1024];
        let count = match self.stream.read(&mut piece) {
            // A server that closes without TLS's own goodbye.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            result => result?,
        };
        self.input.extend_from_slice(&piece[..count]);
        Ok(count > 0)
    }

    /// Everything up to and with `end`.
    pub fn until(&mut self, end: &[u8]) -> std::io::Result<Vec<u8>> {
        loop {
            if let Some(at) = self.input.windows(end.len()).position(|window| window == end) {
                return Ok(self.input.drain(..at + end.len()).collect());
            }
            if !self.more()? {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// The next `count` bytes.
    pub fn exactly(&mut self, count: usize) -> std::io::Result<Vec<u8>> {
        while self.input.len() < count {
            if !self.more()? {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(self.input.drain(..count).collect())
    }

    /// Everything until the server closes.
    pub fn rest(&mut self) -> std::io::Result<Vec<u8>> {
        while self.more()? {}
        Ok(std::mem::take(&mut self.input))
    }

    /// An answer's status and header.
    pub fn head(&mut self) -> std::io::Result<Answer> {
        let head = String::from_utf8_lossy(&self.until(b"\r\n\r\n")?).into_owned();
        let mut lines = head.trim_end().split("\r\n");
        let status = lines.next().and_then(|line| line.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok());
        let status = status.ok_or_else(|| std::io::Error::other(format!("no status in {head:?}")))?;
        let field = |line: &str| {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            (name.to_string(), value.trim_start().to_string())
        };
        Ok(Answer { status, headers: lines.map(field).collect(), body: Vec::new() })
    }

    /// The whole answer to a request of `method`.
    pub fn answer(&mut self, method: &str) -> std::io::Result<Answer> {
        let mut answer = self.head()?;
        if method == "HEAD" || matches!(answer.status, 100..200 | 204 | 304) {
            return Ok(answer);
        }
        if answer.header("Transfer-Encoding").is_some_and(|coding| coding.eq_ignore_ascii_case("chunked")) {
            loop {
                let line = String::from_utf8_lossy(&self.until(b"\r\n")?).into_owned();
                let size = usize::from_str_radix(line.trim(), 16).map_err(std::io::Error::other)?;
                let mut chunk = self.exactly(size + 2)?;
                if chunk.split_off(size) != b"\r\n" {
                    return Err(std::io::Error::other("a chunk longer than it says"));
                }
                if size == 0 {
                    return Ok(answer);
                }
                answer.body.extend(chunk);
            }
        }
        answer.body = match answer.header("Content-Length") {
            Some(length) => self.exactly(length.parse().map_err(std::io::Error::other)?)?,
            None => self.rest()?,
        };
        Ok(answer)
    }

    /// Sends `request` whole and reads its answer.
    pub fn ask(&mut self, request: &str) -> std::io::Result<Answer> {
        self.send(request.as_bytes())?;
        self.answer(request.split(' ').next().unwrap_or_default())
    }
}
