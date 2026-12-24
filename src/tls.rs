//! Whom this tool takes for the BMC over TLS, before it sends it a password or puts a page of its in front of a browser:
//!
//! - **The system's trust** ([`Trust::System`]), as a browser's: a BMC whose certificate a CA issued for the name it is
//!   addressed by, through the operating system's own verifier.
//! - **One certificate, pinned** ([`Trust::Pinned`]), by the SHA-256 of its DER, as a browser's certificate viewer shows
//!   it: the BMC's own self-signed one, as Supermicro ships them (`CN=IPMI`, often expired). Its name and dates aren't
//!   checked, its key is: the BMC must still sign the handshake with it.
//!
//! [`any`] takes any certificate, and is used only where nothing secret is sent: to read the certificate a BMC serves,
//! so that it can be pinned (`x10-ikvm-fix cert`), and to ask whether a BMC answers at all while it restarts.
//!
//! TLS 1.2 is kept on beside 1.3: 3.90's own web server speaks nothing newer, and the one this tool puts in its place
//! nothing older.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;

/// How long a connection may take to open, and its handshake.
const CONNECT_WITHIN: Duration = Duration::from_secs(15);

/// Whom to take for the BMC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// The operating system's trust, for the name the BMC is addressed by.
    System,
    /// The one certificate whose DER has this SHA-256.
    Pinned([u8; 32]),
}

impl Trust {
    /// `--cert-sha256`'s value: 64 hex digits, in either case, colons between pairs or not, as browsers and openssl
    /// write a fingerprint.
    pub fn pinned(text: &str) -> Result<Trust> {
        let hex: String = text.chars().filter(|c| *c != ':').collect();
        ensure!(
            hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()),
            "--cert-sha256 {text:?}: a SHA-256 is 64 hex digits, colons between pairs or not"
        );
        let mut sha = [0u8; 32];
        for (at, byte) in sha.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * at..2 * at + 2], 16)?;
        }
        Ok(Trust::Pinned(sha))
    }

    /// A TLS client's configuration that takes the BMC only as this says.
    pub fn config(&self) -> Result<Arc<ClientConfig>> {
        let builder = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?;
        let config = match self {
            Trust::System => {
                use rustls_platform_verifier::BuilderVerifierExt as _;
                builder.with_platform_verifier()?.with_no_client_auth()
            }
            Trust::Pinned(sha) => builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pinned { sha: *sha, provider: provider() }))
                .with_no_client_auth(),
        };
        Ok(Arc::new(config))
    }

    /// How a line says it.
    pub fn said(&self) -> String {
        match self {
            Trust::System => "trusted by this system for its name".to_string(),
            Trust::Pinned(sha) => format!("the certificate pinned, SHA-256 {}", hex(sha)),
        }
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// `bytes` in lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of a certificate's DER, in lowercase hex: its fingerprint, as `--cert-sha256` takes it.
pub fn fingerprint(der: &[u8]) -> String {
    hex(&Sha256::digest(der))
}

/// The pinned certificate's verifier: the server's own certificate must have the pinned SHA-256, and the handshake must
/// be signed with its key, as the crypto provider checks any.
#[derive(Debug)]
struct Pinned {
    sha: [u8; 32],
    provider: Arc<CryptoProvider>,
}

/// The verifier of [`any`]: any certificate, the handshake still signed with its key.
#[derive(Debug)]
struct Anything {
    provider: Arc<CryptoProvider>,
}

macro_rules! signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.provider.signature_verification_algorithms.supported_schemes()
        }
    };
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let sha: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if sha == self.sha {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(format!(
                "the BMC's certificate has the SHA-256 {}, not the one pinned, {}",
                hex(&sha),
                hex(&self.sha)
            )))
        }
    }

    signatures!();
}

impl ServerCertVerifier for Anything {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    signatures!();
}

/// A TLS client's configuration that takes any certificate: never for a request with a password or a session in it.
pub fn any() -> Arc<ClientConfig> {
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring's provider has the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anything { provider: provider() }))
        .with_no_client_auth();
    Arc::new(config)
}

/// Where an `https://` or `http://` address points: its scheme, the host as a request's `Host` names it, the port, and
/// the name TLS asks the server for.
#[derive(Debug, Clone)]
pub struct Address {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub server_name: ServerName<'static>,
}

impl Address {
    /// `url`, `https://HOST[:PORT]` or `http://HOST[:PORT]`, with no path but `/`.
    pub fn parse(url: &str) -> Result<Address> {
        let parsed = reqwest::Url::parse(url).with_context(|| format!("{url:?} isn't an address"))?;
        let https = match parsed.scheme() {
            "https" => true,
            "http" => false,
            scheme => bail!("{url}: an https:// address, not {scheme}://"),
        };
        ensure!(
            parsed.path() == "/" && parsed.query().is_none(),
            "{url}: the BMC's address alone, https://HOST or https://HOST:PORT, with no path"
        );
        ensure!(
            parsed.username().is_empty() && parsed.password().is_none(),
            "{url}: the login goes in --user and BMC_PASSWORD, not in the address"
        );
        let port = parsed.port_or_known_default().ok_or_else(|| anyhow!("{url} has no port"))?;
        let (host, server_name) = match parsed.host().ok_or_else(|| anyhow!("{url} has no host"))? {
            url::Host::Domain(name) => (
                name.to_string(),
                ServerName::try_from(name.to_string()).with_context(|| format!("{name} isn't a host's name"))?,
            ),
            url::Host::Ipv4(ip) => (ip.to_string(), ServerName::IpAddress(std::net::IpAddr::V4(ip).into())),
            url::Host::Ipv6(ip) => (format!("[{ip}]"), ServerName::IpAddress(std::net::IpAddr::V6(ip).into())),
        };
        let host = if parsed.port().is_some() { format!("{host}:{port}") } else { host };
        Ok(Address { https, host, port, server_name })
    }

    /// The origin: `https://192.0.2.10` or `https://bmc.example.com:8443`.
    pub fn origin(&self) -> String {
        format!("{}://{}", if self.https { "https" } else { "http" }, self.host)
    }

    /// Where to connect: the host, without its port, resolved, and the port.
    pub fn resolve(&self) -> Result<std::net::SocketAddr> {
        use std::net::ToSocketAddrs as _;
        let name = match &self.server_name {
            ServerName::DnsName(name) => name.as_ref().to_string(),
            ServerName::IpAddress(ip) => std::net::IpAddr::from(*ip).to_string(),
            _ => bail!("{} isn't a name or an address", self.host),
        };
        (name.as_str(), self.port)
            .to_socket_addrs()
            .with_context(|| format!("resolving {name}"))?
            .next()
            .ok_or_else(|| anyhow!("{name} has no address"))
    }
}

/// The certificate the server at `url` serves, its DER, read over TLS with `config`: an error if `config` doesn't take
/// it, or for a plain `http://` address.
pub async fn served(url: &str, config: Arc<ClientConfig>) -> Result<Vec<u8>> {
    let address = Address::parse(url)?;
    ensure!(address.https, "{url} isn't served over TLS");
    let at = address.resolve()?;
    let tcp = tokio::time::timeout(CONNECT_WITHIN, TcpStream::connect(at))
        .await
        .map_err(|_| anyhow!("no connection to {at} within {} s", CONNECT_WITHIN.as_secs()))?
        .with_context(|| format!("connecting to {at}"))?;
    let tls = tokio::time::timeout(
        CONNECT_WITHIN,
        tokio_rustls::TlsConnector::from(config).connect(address.server_name.clone(), tcp),
    )
    .await
    .map_err(|_| anyhow!("no TLS handshake with {} within {} s", address.host, CONNECT_WITHIN.as_secs()))?
    .with_context(|| format!("TLS with {}", address.host))?;
    let (_, connection) = tls.get_ref();
    let chain = connection.peer_certificates().ok_or_else(|| anyhow!("{} sent no certificate", address.host))?;
    Ok(chain.first().ok_or_else(|| anyhow!("{} sent no certificate", address.host))?.as_ref().to_vec())
}
