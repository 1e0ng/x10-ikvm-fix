//! TLS 1.3 alone, with the certificate and the key of /nv/server.pem.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rustls::crypto::ring as provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::version::TLS13;
use rustls::{ServerConfig, SignatureScheme};

use crate::log;
use crate::text::find;

/// The one certificate, whatever name a client asks for.
#[derive(Debug)]
struct Only(Arc<CertifiedKey>);

impl ResolvesServerCert for Only {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// The certificate's chain and its key in `pem`, one file as lighttpd has them, in either order.
fn certified(pem: &[u8]) -> Result<CertifiedKey, String> {
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("its certificate can't be read: {error}"))?;
    let first = chain.first().ok_or("it has no certificate")?;
    let key = PrivateKeyDer::from_pem_slice(pem).map_err(|error| format!("its key can't be read: {error}"))?;
    let key = provider::sign::any_supported_type(&key)
        .map_err(|error| format!("its key can't be used, an RSA key needs 2048 to 4096 bits: {error}"))?;
    if let Some(public) = key.public_key() {
        // The key's own number or point is in the certificate, or the certificate is another key's. rustls would read
        // the certificate for this, and refuses some that a browser takes all the same.
        let public: &[u8] = public.as_ref();
        if find(first, &public[public.len().saturating_sub(64)..]).is_none() {
            return Err("its certificate is another key's".to_string());
        }
    }
    // TLS 1.3 signs with these for RSA; an elliptic key has its own.
    let schemes = [
        SignatureScheme::RSA_PSS_SHA256,
        SignatureScheme::ECDSA_NISTP256_SHA256,
        SignatureScheme::ECDSA_NISTP384_SHA384,
    ];
    if key.choose_scheme(&schemes).is_none() {
        return Err("its key is of a kind TLS 1.3 doesn't know".to_string());
    }
    Ok(CertifiedKey::new(chain, key))
}

/// The certificate and the key in the file `pem`, found fit to serve with.
pub fn load(pem: &Path) -> Result<Arc<CertifiedKey>, String> {
    let named = |what: String| format!("{}: {what}", pem.display());
    let bytes = std::fs::read(pem).map_err(|error| named(error.to_string()))?;
    certified(&bytes).map(Arc::new).map_err(named)
}

/// As [`load`], but a file this server can't serve with, one with an RSA key of 1024 bits say, which the web interface
/// takes, is first replaced by `maker`: the firmware's own program for it, which /etc/init.d/httpd runs for each
/// certificate that it finds wrong itself. A BMC whose web interface doesn't start has nowhere left to upload another.
pub fn load_or_make(pem: &Path, maker: &mut Command) -> Result<Arc<CertifiedKey>, String> {
    let wrong = match load(pem) {
        Ok(key) => return Ok(key),
        Err(wrong) => wrong,
    };
    let said = format!("{wrong}: the BMC makes a certificate of its own in its place");
    // The script's output, the BMC's console, and the log.
    println!("{said}");
    log::say(&said);
    // How it ended says nothing: the firmware's own ends with a 0 whatever came of it.
    maker.status().map_err(|error| format!("{wrong}, and no other can be made: {error}"))?;
    load(pem).map_err(|still| format!("{wrong}, and the one made in its place is no better: {still}"))
}

/// How this server speaks TLS, with `key`. It waits for the kernel's random numbers, which a BMC that has just been
/// started may not have yet, so the script that starts the server isn't held up with it: examples/bmc-web.rs.
pub fn config(key: Arc<CertifiedKey>) -> Result<Arc<ServerConfig>, String> {
    let mut crypto = provider::default_provider();
    // ChaCha20 first: this processor has nothing for AES, and sends three times as much a second with it.
    crypto.cipher_suites = vec![
        provider::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
        provider::cipher_suite::TLS13_AES_128_GCM_SHA256,
        provider::cipher_suite::TLS13_AES_256_GCM_SHA384,
    ];
    let mut config = ServerConfig::builder_with_provider(Arc::new(crypto))
        .with_protocol_versions(&[&TLS13])
        .map_err(|error| error.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Only(key)));
    config.ignore_client_order = true;
    // Sessions are kept by the clients, each in a ticket only this server can read, so that however many come they take
    // no memory here. A resumed one saves the RSA signature, most of a handshake's work.
    config.ticketer = provider::Ticketer::new().map_err(|error| format!("the tickets' key can't be made: {error}"))?;
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &str = include_str!("../tests/fixtures/server.pem");

    #[test]
    fn a_certificate_and_its_key_are_taken_in_any_order_and_form() {
        let key = &PEM[PEM.find("-----BEGIN PRIVATE").unwrap()..];
        let certificate = &PEM[..PEM.len() - key.len()];
        let older = include_str!("../tests/fixtures/pkcs1.pem");
        for pem in [PEM.to_string(), format!("{key}{certificate}"), format!("{older}{certificate}{certificate}")] {
            assert!(!certified(pem.as_bytes()).unwrap().cert.is_empty());
        }
    }

    #[test]
    fn what_can_t_serve_is_said() {
        let key = &PEM[PEM.find("-----BEGIN PRIVATE").unwrap()..];
        let certificate = &PEM[..PEM.len() - key.len()];
        let other = include_str!("../tests/fixtures/other-key.pem");
        for (pem, says) in [
            (String::new(), "no certificate"),
            (certificate.to_string(), "key can't be read"),
            (key.to_string(), "no certificate"),
            (format!("{certificate}{other}"), "another key's"),
            (format!("{certificate}{}", include_str!("../tests/fixtures/small-key.pem")), "2048 to 4096"),
        ] {
            match certified(pem.as_bytes()) {
                Ok(_) => panic!("taken, where it should say {says}"),
                Err(error) => assert!(error.contains(says), "{error}"),
            }
        }
        assert!(load(Path::new("/nowhere/server.pem")).is_err());
    }

    #[test]
    fn a_certificate_that_can_t_serve_is_replaced_by_the_firmware_s_own_program() {
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let good = format!("{fixtures}/server.pem");
        let pem = std::env::temp_dir().join(format!("bmcweb-made-{}.pem", std::process::id()));
        let short = PEM[..PEM.find("-----BEGIN PRIVATE").unwrap()].to_string()
            + include_str!("../tests/fixtures/small-key.pem");

        std::fs::write(&pem, &short).unwrap();
        let made = load_or_make(&pem, Command::new("cp").arg(&good).arg(&pem)).unwrap();
        assert_eq!(made.cert, load(Path::new(&good)).unwrap().cert);
        // Now it is fine, so nothing is made: this program isn't there.
        assert!(load_or_make(&pem, &mut Command::new("/nowhere/CA.sh")).is_ok());

        for (maker, says) in [("true", "no better"), ("/nowhere/CA.sh", "no other can be made")] {
            std::fs::write(&pem, &short).unwrap();
            let error = load_or_make(&pem, &mut Command::new(maker)).unwrap_err();
            assert!(error.contains("2048 to 4096") && error.contains(says), "{error}");
        }
        std::fs::remove_file(&pem).unwrap();
    }
}
