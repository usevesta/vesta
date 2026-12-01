//! HTTPS for the devices that ask for it, and how the home knows it is
//! talking to its own device.
//!
//! Source: Shelly's Gen2+ API documentation, "Sys" → "Enhanced Security"
//! (<https://shelly-api-docs.shelly.cloud/gen2/ComponentsAndServices/Sys>)
//! and "Setting up HTTPS on your Shelly device"
//! (<https://shelly-api-docs.shelly.cloud/gen2/General/CustomHTTPSCertificates>):
//!
//! - "Devices shipped from factory with firmware 2.0.0+ come with HTTPS
//!   already enabled using certificates issued by Shelly's internal PKI";
//!   on them `enhanced_security` is on and cannot be turned off.
//! - "The plain HTTP listener on port 80 continues to operate but will
//!   redirect all requests to HTTPS when enhanced_security is enabled";
//!   HTTPS is "available on port 443".
//! - "Devices that were updated to firmware 2.0.0+ (but not originally
//!   shipped with it) do not have factory-provisioned certificates and
//!   serve only plain HTTP by default."
//!
//! Shelly's internal authority is not published, and a device on the home
//! network has no name a public authority could vouch for, so the usual
//! check (a chain to a trusted root, a matching name) cannot be done.
//! Instead, the key is **pinned**: the first time the home meets a device
//! that asks for HTTPS (when it is added from the panel), it notes the
//! SHA-256 of its certificate's public key (its SubjectPublicKeyInfo, as
//! RFC 7469's `pin-sha256`), and from then on accepts that key only.
//!
//! What is checked, on every connection, by rustls (ring), never by code of
//! this crate:
//! - the handshake's signature, against the public key of the certificate
//!   the device sent ([`rustls::crypto::verify_tls12_signature`],
//!   [`rustls::crypto::verify_tls13_signature`]): the device proves it
//!   holds the private key;
//! - that key is the pinned one ([`Verifier`]). This replaces the chain and
//!   name checks, and only those: nothing else is switched off.
//!
//! Not checked: the certificate's dates (a pinned key does not expire with
//! them, and a device may not know the time), its issuer and its names.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::rpc::Failure;

/// Where a device serves HTTPS unless its redirect says otherwise.
pub const DEFAULT_PORT: u16 = 443;

/// The SHA-256 of a device certificate's public key (its
/// SubjectPublicKeyInfo, DER). Not a secret: it identifies the device, it
/// opens nothing. Written as base64 (`"Gh4T…="`), like RFC 7469's
/// `pin-sha256`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyPin([u8; 32]);

/// Not the pin of a key: 32 bytes in base64.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not the SHA-256 of a public key in base64")]
pub struct InvalidKeyPin;

impl KeyPin {
    /// The pin of the key in `certificate`.
    pub(crate) fn of(certificate: &CertificateDer<'_>) -> Result<Self, rustls::Error> {
        let parsed = ParsedCertificate::try_from(certificate)?;
        let spki = parsed.subject_public_key_info();
        let digest = Sha256::digest(spki.as_ref());
        let mut pin = [0u8; 32];
        pin.copy_from_slice(&digest);
        Ok(Self(pin))
    }

    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
}

impl FromStr for KeyPin {
    type Err = InvalidKeyPin;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = STANDARD.decode(text.trim()).map_err(|_| InvalidKeyPin)?;
        let pin: [u8; 32] = bytes.try_into().map_err(|_| InvalidKeyPin)?;
        Ok(Self(pin))
    }
}

impl TryFrom<String> for KeyPin {
    type Error = InvalidKeyPin;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<KeyPin> for String {
    fn from(pin: KeyPin) -> Self {
        pin.to_base64()
    }
}

impl fmt::Debug for KeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyPin({})", self.to_base64())
    }
}

impl fmt::Display for KeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64())
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// What the last certificate shown was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Key(KeyPin),
    /// A certificate rustls could not read: never the pinned key.
    Unreadable,
}

/// Accepts the device whose key is pinned, or, at first contact, notes
/// the key of whatever answers. Either way rustls still verifies the
/// handshake's signature against that key.
#[derive(Debug)]
pub(crate) struct Verifier {
    /// `None`: first contact (any key, noted).
    expected: Option<KeyPin>,
    provider: Arc<CryptoProvider>,
    /// The last certificate shown (not refreshed by a resumed session,
    /// which shows none).
    seen: Mutex<Option<Seen>>,
}

impl Verifier {
    pub(crate) fn pinned(pin: KeyPin) -> Self {
        Self {
            expected: Some(pin),
            provider: provider(),
            seen: Mutex::new(None),
        }
    }

    fn first_contact() -> Self {
        Self {
            expected: None,
            provider: provider(),
            seen: Mutex::new(None),
        }
    }

    fn seen(&self) -> Option<Seen> {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn see(&self, seen: Seen) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(seen);
    }

    /// Forgets the last key seen (before a new connection).
    pub(crate) fn forget(&self) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The last connection showed a key other than the pinned one (or a
    /// certificate that could not be read).
    pub(crate) fn mismatch(&self) -> bool {
        match (self.expected, self.seen()) {
            (Some(expected), Some(Seen::Key(seen))) => expected != seen,
            (Some(_), Some(Seen::Unreadable)) => true,
            _ => false,
        }
    }

    /// A rustls client set-up that trusts this verifier only.
    pub(crate) fn client_config(self: Arc<Self>) -> Result<ClientConfig, Failure> {
        let provider = Arc::clone(&self.provider);
        Ok(ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Failure::Protocol(format!("cannot set up a secure connection: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(self)
            .with_no_client_auth())
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let pin = match KeyPin::of(end_entity) {
            Ok(pin) => pin,
            Err(error) => {
                self.see(Seen::Unreadable);
                return Err(error);
            }
        };
        self.see(Seen::Key(pin));
        match self.expected {
            Some(expected) if expected != pin => Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Opens a TCP connection to `host:port` and completes a TLS handshake that
/// `verifier` accepts, within `limit`.
async fn handshake(
    host: &str,
    port: u16,
    verifier: Arc<Verifier>,
    limit: Duration,
) -> Result<TlsStream<TcpStream>, Failure> {
    let config = Arc::new(Arc::clone(&verifier).client_config()?);
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| Failure::Protocol("not an address a connection can be made to".to_owned()))?;
    let connect = async {
        let tcp = TcpStream::connect((host, port))
            .await
            .map_err(|_| Failure::Unreachable)?;
        let _ = tcp.set_nodelay(true);
        TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|error| {
                if verifier.mismatch() {
                    Failure::KeyChanged
                } else {
                    Failure::Protocol(format!("no secure connection: {error}"))
                }
            })
    };
    tokio::time::timeout(limit, connect)
        .await
        .map_err(|_| Failure::Timeout)?
}

/// First contact with a device that asks for HTTPS: a whole handshake (the
/// device proves it holds the key it shows), and the pin of that key.
/// Trust on first use: whoever answers at that moment is believed, so it
/// happens in one place only, when the device is added from the panel.
pub(crate) async fn first_contact(
    host: &str,
    port: u16,
    limit: Duration,
) -> Result<KeyPin, Failure> {
    let verifier = Arc::new(Verifier::first_contact());
    let stream = handshake(host, port, Arc::clone(&verifier), limit).await?;
    drop(stream);
    match verifier.seen() {
        Some(Seen::Key(pin)) => Ok(pin),
        _ => Err(Failure::Protocol(
            "the device showed no certificate that could be read".to_owned(),
        )),
    }
}

/// A secure connection to the device whose key is `pin`
/// ([`Failure::KeyChanged`] when another key answers).
pub(crate) async fn connect(
    host: &str,
    port: u16,
    pin: KeyPin,
    limit: Duration,
) -> Result<TlsStream<TcpStream>, Failure> {
    handshake(host, port, Arc::new(Verifier::pinned(pin)), limit).await
}

/// The HTTPS port a redirect sends to: the port of an `https://`
/// `Location` (443 when it names none), or 443 when there is no `Location`
/// at all (the only redirect the documentation describes is to HTTPS).
/// `None` for a redirect to anything else. Only the port is ever taken: a
/// request is never sent to the host a redirect names.
pub(crate) fn https_port(location: Option<&str>) -> Option<u16> {
    let Some(location) = location else {
        return Some(DEFAULT_PORT);
    };
    let rest = location.trim();
    let scheme = "https://";
    if !rest
        .get(..scheme.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    {
        return None;
    }
    let rest = rest.get(scheme.len()..)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let port = if let Some(after) = authority.strip_prefix('[') {
        // [v6]:port
        let (_, tail) = after.split_once(']')?;
        tail.strip_prefix(':')
    } else {
        if authority.matches(':').count() > 1 {
            return None;
        }
        authority.rsplit_once(':').map(|(_, port)| port)
    };
    match port {
        None => Some(DEFAULT_PORT),
        Some(port) => port.parse::<u16>().ok().filter(|port| *port > 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_reads_back_as_written() {
        let pin = KeyPin([7; 32]);
        let text = pin.to_base64();
        assert_eq!(text.len(), 44);
        assert_eq!(text.parse::<KeyPin>().unwrap(), pin);
        assert_eq!(
            serde_json::to_value(pin).unwrap(),
            serde_json::Value::String(text.clone())
        );
        assert_eq!(
            serde_json::from_value::<KeyPin>(serde_json::Value::String(text)).unwrap(),
            pin
        );
        for bad in ["", "not base64!", "AAAA", &STANDARD.encode([0u8; 31])] {
            assert!(bad.parse::<KeyPin>().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_pin_is_the_public_key_s() {
        let one = rcgen::generate_simple_self_signed(vec!["shellyplus1-000000000001".to_owned()])
            .unwrap();
        let again = rcgen::CertificateParams::new(vec!["another-name".to_owned()])
            .unwrap()
            .self_signed(&one.signing_key)
            .unwrap();
        let other = rcgen::generate_simple_self_signed(vec!["shellyplus1-000000000001".to_owned()])
            .unwrap();
        let pin = KeyPin::of(one.cert.der()).unwrap();
        // Another certificate for the same key: the same pin.
        assert_eq!(KeyPin::of(again.der()).unwrap(), pin);
        // Another key: another pin.
        assert_ne!(KeyPin::of(other.cert.der()).unwrap(), pin);
        // The SHA-256 of the SubjectPublicKeyInfo, nothing else.
        let spki = rcgen::PublicKeyData::subject_public_key_info(&one.signing_key);
        assert_eq!(pin.0.as_slice(), Sha256::digest(&spki).as_slice());
        assert!(KeyPin::of(&CertificateDer::from(vec![1, 2, 3])).is_err());
    }

    /// A TLS server on loopback that shows `certificate` and signs with
    /// `key` (which may not be its key), for `connections` connections, with
    /// TLS 1.3 and 1.2, or 1.2 only (`old`).
    async fn server(
        certificate: CertificateDer<'static>,
        key: &rcgen::KeyPair,
        connections: usize,
        old: bool,
    ) -> u16 {
        use rustls::server::{ClientHello, ResolvesServerCert};
        use rustls::sign::CertifiedKey;

        #[derive(Debug)]
        struct Shows(Arc<CertifiedKey>);
        impl ResolvesServerCert for Shows {
            fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
                Some(Arc::clone(&self.0))
            }
        }

        let der = rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into());
        let signing = rustls::crypto::ring::sign::any_supported_type(&der).unwrap();
        let shows = Shows(Arc::new(CertifiedKey::new(vec![certificate], signing)));
        let versions: &[&rustls::SupportedProtocolVersion] = if old {
            &[&rustls::version::TLS12]
        } else {
            rustls::DEFAULT_VERSIONS
        };
        let config = rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(shows));
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..connections {
                let (tcp, _) = listener.accept().await.unwrap();
                let _ = acceptor.accept(tcp).await;
            }
        });
        port
    }

    const LIMIT: Duration = Duration::from_secs(2);

    #[tokio::test]
    async fn first_contact_notes_the_key_and_later_only_that_key_is_taken() {
        for old in [false, true] {
            let device = rcgen::generate_simple_self_signed(vec!["shelly".to_owned()]).unwrap();
            let other = rcgen::generate_simple_self_signed(vec!["shelly".to_owned()]).unwrap();
            let port = server(device.cert.der().clone(), &device.signing_key, 3, old).await;
            let pin = first_contact("127.0.0.1", port, LIMIT).await.unwrap();
            assert_eq!(pin, KeyPin::of(device.cert.der()).unwrap());
            assert!(connect("127.0.0.1", port, pin, LIMIT).await.is_ok());
            let other_pin = KeyPin::of(other.cert.der()).unwrap();
            assert!(matches!(
                connect("127.0.0.1", port, other_pin, LIMIT).await,
                Err(Failure::KeyChanged)
            ));
        }
    }

    #[tokio::test]
    async fn the_handshake_is_still_signed_by_the_pinned_key() {
        // Something shows the device's certificate (anyone can copy it)
        // but does not hold its private key: the handshake's signature
        // does not verify, at first contact as later.
        for old in [false, true] {
            let device = rcgen::generate_simple_self_signed(vec!["shelly".to_owned()]).unwrap();
            let thief = rcgen::generate_simple_self_signed(vec!["shelly".to_owned()]).unwrap();
            let pin = KeyPin::of(device.cert.der()).unwrap();
            let port = server(device.cert.der().clone(), &thief.signing_key, 2, old).await;
            let failure = connect("127.0.0.1", port, pin, LIMIT).await.err().unwrap();
            assert!(
                matches!(&failure, Failure::Protocol(message) if message.contains("BadSignature")),
                "the key matched, the signature did not (TLS 1.2 only: {old}): {failure:?}"
            );
            assert!(first_contact("127.0.0.1", port, LIMIT).await.is_err());
        }
    }

    #[tokio::test]
    async fn nothing_listening_is_unreachable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(matches!(
            first_contact("127.0.0.1", port, LIMIT).await,
            Err(Failure::Unreachable)
        ));
    }

    #[test]
    fn redirects_give_only_a_port() {
        assert_eq!(https_port(None), Some(443));
        assert_eq!(https_port(Some("https://192.0.2.21/rpc")), Some(443));
        assert_eq!(https_port(Some("https://192.0.2.21/")), Some(443));
        assert_eq!(https_port(Some("HTTPS://192.0.2.21:8443/rpc")), Some(8443));
        assert_eq!(https_port(Some("https://shelly.local:4443")), Some(4443));
        assert_eq!(
            https_port(Some("https://[2001:db8::1]:8443/rpc")),
            Some(8443)
        );
        assert_eq!(https_port(Some("https://[2001:db8::1]/rpc")), Some(443));
        // Somewhere else than HTTPS, or something that is not an address.
        for elsewhere in [
            "http://192.0.2.21/rpc",
            "/rpc",
            "ftp://192.0.2.21",
            "https://",
            "https://user@192.0.2.21/",
            "https://192.0.2.21:0/",
            "https://192.0.2.21:99999/",
            "https://192.0.2.21:x/",
            "https://192.0.2.21:443:80/",
            "httpsé://192.0.2.21/",
            "httpé",
        ] {
            assert_eq!(https_port(Some(elsewhere)), None, "{elsewhere}");
        }
    }
}
