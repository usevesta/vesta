//! HTTP to the device: `POST /rpc` with a whole request frame, one request
//! at a time, a timeout on each, no proxy, a fresh connection every time
//! (the devices answer with `Connection: close`, "RPC Channels": "It does
//! not support connection keepalive").
//!
//! Plain HTTP, or HTTPS to the device's pinned key once it asked for it
//! ([`crate::tls`]). Redirects are never followed: a device that answers
//! plain HTTP with one is asking for HTTPS ([`Failure::AsksForHttps`]),
//! and only the caller decides what to do about it. A device reached over
//! HTTPS that shows another key is refused ([`Failure::KeyChanged`]).
//!
//! A device with a password answers `401` with a digest challenge; the
//! request is sent once more with the proof, and the nonce is kept for the
//! next requests (see [`crate::digest`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use serde_json::Value;
use vesta_core::DriverError;

use crate::config::{Password, Route};
use crate::digest::{Challenge, Session};
use crate::rpc::{Answer, Failure, Request, answer_of};
use crate::tls::{self, KeyPin, Verifier};

/// Longest answer read (a full status or config of the largest devices is
/// a few tens of KiB).
pub(crate) const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const RPC_PATH: &str = "/rpc";

/// The HTTPS client for one pinned key, and its verifier (which tells a
/// changed key from other failures).
struct Secure {
    pin: KeyPin,
    verifier: Arc<Verifier>,
    client: reqwest::Client,
}

pub(crate) struct Http {
    /// Plain HTTP only: its TLS set-up trusts nothing.
    plain: reqwest::Client,
    /// Built the first time the device is reached over HTTPS.
    secure: Mutex<Option<Secure>>,
    timeout: Duration,
    password: Option<Password>,
    /// The device's last challenge, reused while it accepts it.
    session: Mutex<Option<Session>>,
    /// One request at a time: the device counts nonce uses in order.
    one_at_a_time: tokio::sync::Mutex<()>,
    next_id: AtomicU64,
    src: String,
}

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http")
            .field("password", &self.password.is_some())
            .finish_non_exhaustive()
    }
}

fn request_error(error: &reqwest::Error) -> Failure {
    if error.is_timeout() {
        Failure::Timeout
    } else if error.is_connect() {
        Failure::Unreachable
    } else {
        Failure::Protocol(format!("request failed: {error}"))
    }
}

/// TLS that trusts no certificate, for the plain-HTTP client: reqwest still
/// needs a TLS set-up (and panics without one once rustls is in the build),
/// so it gets one that can reach nothing.
fn no_tls() -> Result<rustls::ClientConfig, DriverError> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| DriverError::InvalidConfig(format!("cannot set up the HTTP client: {e}")))?
    .with_root_certificates(rustls::RootCertStore::empty())
    .with_no_client_auth();
    Ok(config)
}

/// What both clients share: a timeout on everything, no pool, no proxy,
/// never a redirect. The pinned one sends nothing but HTTPS (`secure`).
fn client(
    timeout: Duration,
    tls: rustls::ClientConfig,
    secure: bool,
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .https_only(secure)
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(2)))
        .pool_max_idle_per_host(0)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("vesta")
        .build()
        .map_err(|e| e.to_string())
}

/// What a redirect asks for: HTTPS (at the port of its `Location`), or
/// something this driver does not go to.
pub(crate) fn redirected(location: Option<&str>) -> Failure {
    match tls::https_port(location) {
        Some(port) => Failure::AsksForHttps { port },
        None => Failure::Protocol("the device redirects somewhere else than HTTPS".to_owned()),
    }
}

impl Http {
    pub(crate) fn new(
        timeout: Duration,
        password: Option<Password>,
        src: String,
    ) -> Result<Self, DriverError> {
        let plain = client(timeout, no_tls()?, false).map_err(|e| {
            DriverError::InvalidConfig(format!("cannot create the HTTP client: {e}"))
        })?;
        Ok(Self {
            plain,
            secure: Mutex::new(None),
            timeout,
            password,
            session: Mutex::new(None),
            one_at_a_time: tokio::sync::Mutex::new(()),
            next_id: AtomicU64::new(1),
            src,
        })
    }

    /// The HTTPS client for `pin` (made once per key).
    fn secure(&self, pin: KeyPin) -> Result<(reqwest::Client, Arc<Verifier>), Failure> {
        let mut secure = self.secure.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(made) = secure.as_ref()
            && made.pin == pin
        {
            return Ok((made.client.clone(), Arc::clone(&made.verifier)));
        }
        let verifier = Arc::new(Verifier::pinned(pin));
        let config = Arc::clone(&verifier).client_config()?;
        let client = client(self.timeout, config, true)
            .map_err(|e| Failure::Protocol(format!("cannot create the HTTPS client: {e}")))?;
        *secure = Some(Secure {
            pin,
            verifier: Arc::clone(&verifier),
            client: client.clone(),
        });
        Ok((client, verifier))
    }

    fn header(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .map(|session| session.http_header(RPC_PATH))
    }

    /// Sends `request` to the device by `route` and reads its answer.
    pub(crate) async fn call(&self, route: &Route, request: Request) -> Result<Answer, Failure> {
        self.send(route, request.method(), |id, src| {
            Value::Object(request.frame(id, src)).to_string()
        })
        .await
    }

    /// One request of the set-up list (`new_device::setup`), on the home
    /// network: protecting a device just set up, and checking it again.
    /// Never the everyday list's way in: only this flow sends these.
    pub(crate) async fn call_setup(
        &self,
        route: &Route,
        setup: &crate::new_device::setup::Setup<'_>,
    ) -> Result<Answer, Failure> {
        self.send(route, setup.method(), |id, src| {
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "src": src,
                "method": setup.method(),
                "params": setup.params(),
            })
            .to_string()
        })
        .await
    }

    /// Sends one frame, `body(id, src)`, answering challenges with the
    /// password and following no redirect.
    async fn send(
        &self,
        route: &Route,
        method: &str,
        body: impl FnOnce(u64, &str) -> String,
    ) -> Result<Answer, Failure> {
        let _turn = self.one_at_a_time.lock().await;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = body(id, &self.src);
        let url = route.url(RPC_PATH, false);
        let (client, verifier) = match &route.https {
            None => (self.plain.clone(), None),
            Some(https) => {
                let (client, verifier) = self.secure(https.public_key_sha256)?;
                (client, Some(verifier))
            }
        };
        let mut fresh_challenge = false;
        loop {
            let mut builder = client
                .post(&url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone());
            if let Some(header) = self.header() {
                builder = builder.header(AUTHORIZATION, header);
            }
            if let Some(verifier) = &verifier {
                verifier.forget();
            }
            let mut response = builder.send().await.map_err(|e| match &verifier {
                Some(verifier) if verifier.mismatch() => Failure::KeyChanged,
                _ => request_error(&e),
            })?;
            let status = response.status();
            if status.is_redirection() {
                if route.https.is_some() {
                    return Err(Failure::Protocol(
                        "the device redirected a secure request".to_owned(),
                    ));
                }
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok());
                return Err(redirected(location));
            }
            if status == StatusCode::UNAUTHORIZED {
                let password = self.password.as_ref().ok_or(Failure::NeedsPassword)?;
                if fresh_challenge {
                    // A brand-new nonce and still refused: the password.
                    return Err(Failure::WrongPassword);
                }
                let challenge = response
                    .headers()
                    .get_all(WWW_AUTHENTICATE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .find_map(|value| Challenge::from_header(value).ok())
                    .ok_or_else(|| {
                        Failure::Protocol(
                            "the device asked for a password it did not describe".into(),
                        )
                    })?;
                *self.session.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(Session::new(password, challenge));
                fresh_challenge = true;
                continue;
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(Failure::Throttled);
            }
            if !status.is_success() {
                return Err(Failure::Protocol(format!(
                    "{method} answered HTTP {}",
                    status.as_u16()
                )));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| request_error(&e))? {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(Failure::Protocol(format!("{method} answered too much")));
                }
                bytes.extend_from_slice(&chunk);
            }
            let frame: Value = serde_json::from_slice(&bytes)
                .map_err(|_| Failure::Protocol(format!("{method} did not answer JSON")))?;
            return answer_of(&frame);
        }
    }
}
