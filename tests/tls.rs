//! Whom the tool takes for the BMC (src/tls.rs): a pinned certificate by its SHA-256, and no other; the system's
//! trust, which a self-signed certificate doesn't have; any certificate where nothing secret is sent; and the BMC's
//! address read. Against a TLS server of the test's own, with a self-signed certificate as a BMC's is.

use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use x10_ikvm_fix::tls::{self, Address, Trust};

async fn server() -> (String, Vec<u8>) {
    server_of(rustls::DEFAULT_VERSIONS).await
}

/// A TLS server on 127.0.0.1 that speaks `versions`, with a new self-signed certificate, as a BMC's own is: its address
/// and the certificate's DER. It answers each connection's first bytes with an HTTP 200, then closes it.
async fn server_of(versions: &[&'static rustls::SupportedProtocolVersion]) -> (String, Vec<u8>) {
    let certified = rcgen::generate_simple_self_signed(vec!["IPMI".to_string()]).unwrap();
    let der = certified.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(der.clone())], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let mut buffer = [0u8; 1024];
                    let _ = tls.read(&mut buffer).await;
                    let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    (format!("https://{at}"), der)
}

#[tokio::test]
async fn a_pinned_certificate_is_taken_by_its_sha256_and_no_other() {
    let (url, der) = server().await;
    let read = tls::served(&url, tls::any()).await.unwrap();
    assert_eq!(read, der, "any() reads the certificate served, to pin it");

    let pinned = Trust::pinned(&tls::fingerprint(&der)).unwrap();
    assert_eq!(tls::served(&url, pinned.config().unwrap()).await.unwrap(), der);

    let other = Trust::pinned(&"ab".repeat(32)).unwrap();
    let error = format!("{:#}", tls::served(&url, other.config().unwrap()).await.unwrap_err());
    assert!(error.contains("not the one pinned"), "{error}");

    let error = format!("{:#}", tls::served(&url, Trust::System.config().unwrap()).await.unwrap_err());
    assert!(error.contains("TLS with 127.0.0.1"), "a self-signed certificate isn't the system's to trust: {error}");
}

#[tokio::test]
async fn an_http_client_over_a_pinned_certificate_reaches_the_bmc_and_over_another_doesnt() {
    let (url, der) = server().await;
    let pinned = Trust::pinned(&tls::fingerprint(&der)).unwrap().config().unwrap();
    let client = x10_ikvm_fix::bmc::client(&pinned, std::time::Duration::from_secs(10)).unwrap();
    let answer = client.get(format!("{url}/")).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    let other = Trust::pinned(&"cd".repeat(32)).unwrap().config().unwrap();
    let client = x10_ikvm_fix::bmc::client(&other, std::time::Duration::from_secs(10)).unwrap();
    assert!(
        client.get(format!("{url}/")).send().await.is_err(),
        "no request reaches a BMC whose certificate isn't the pinned one"
    );
}

#[tokio::test]
async fn a_bmc_is_reached_whether_it_speaks_tls_1_2_alone_or_1_3_alone() {
    // 3.90's own web server does the one, webserver/, which this tool puts in its place, the other.
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        let (url, der) = server_of(&[version]).await;
        assert_eq!(tls::served(&url, tls::any()).await.unwrap(), der, "{version:?}");
        let pinned = Trust::pinned(&tls::fingerprint(&der)).unwrap().config().unwrap();
        let client = x10_ikvm_fix::bmc::client(&pinned, std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(client.get(format!("{url}/")).send().await.unwrap().status(), 200, "{version:?}");
    }
}

#[test]
fn a_fingerprint_reads_as_browsers_and_openssl_write_it() {
    let lower = "3a".repeat(32);
    let with_colons = vec!["3A"; 32].join(":");
    assert_eq!(Trust::pinned(&lower).unwrap(), Trust::pinned(&with_colons).unwrap());
    assert!(Trust::pinned(&"3a".repeat(31)).is_err(), "too short");
    assert!(Trust::pinned(&"zz".repeat(32)).is_err(), "not hex");
    assert_eq!(Trust::pinned(&lower).unwrap().said(), format!("the certificate pinned, SHA-256 {lower}"));
}

#[test]
fn the_bmcs_address_is_its_origin_alone() {
    let address = Address::parse("https://192.0.2.10").unwrap();
    assert_eq!((address.host.as_str(), address.port, address.https), ("192.0.2.10", 443, true));
    assert_eq!(address.origin(), "https://192.0.2.10");
    assert_eq!(Address::parse("https://bmc.example.com:8443/").unwrap().origin(), "https://bmc.example.com:8443");
    assert_eq!(Address::parse("https://[2001:db8::10]").unwrap().origin(), "https://[2001:db8::10]");
    assert_eq!(Address::parse("http://127.0.0.1:8080").unwrap().port, 8080);
    let error = |url: &str| format!("{:#}", Address::parse(url).unwrap_err());
    assert!(error("https://192.0.2.10/cgi/login.cgi").contains("with no path"));
    assert!(error("https://ADMIN:secret@192.0.2.10").contains("not in the address"));
    assert!(error("ftp://192.0.2.10").contains("not ftp://"));
    assert!(error("192.0.2.10").contains("isn't an address"));
}
