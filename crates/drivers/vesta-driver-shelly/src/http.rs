//! Plain HTTP to the device: `POST /rpc` with a whole request frame, one
//! request at a time, a timeout on each, no proxy, no redirects, a fresh
//! connection every time (the devices answer with `Connection: close`,
//! "RPC Channels": "It does not support connection keepalive").
//!
//! A device with a password answers `401` with a digest challenge; the
//! request is sent once more with the proof, and the nonce is kept for the
//! next requests (see [`crate::digest`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use serde_json::Value;
use vesta_core::DriverError;

use crate::config::{Address, Password};
use crate::digest::{Challenge, Session};
use crate::rpc::{Answer, Failure, Request, answer_of};

/// Longest answer read (a full status or config of the largest devices is
/// a few tens of KiB).
pub(crate) const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const RPC_PATH: &str = "/rpc";

pub(crate) struct Http {
    client: reqwest::Client,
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

/// TLS that trusts no certificate. The devices speak plain HTTP; reqwest
/// still needs a TLS set-up (and panics without one once rustls is in the
/// build), so it gets one that can reach nothing.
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

impl Http {
    pub(crate) fn new(
        timeout: Duration,
        password: Option<Password>,
        src: String,
    ) -> Result<Self, DriverError> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(no_tls()?)
            .https_only(false)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(2)))
            .pool_max_idle_per_host(0)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("vesta")
            .build()
            .map_err(|e| {
                DriverError::InvalidConfig(format!("cannot create the HTTP client: {e}"))
            })?;
        Ok(Self {
            client,
            password,
            session: Mutex::new(None),
            one_at_a_time: tokio::sync::Mutex::new(()),
            next_id: AtomicU64::new(1),
            src,
        })
    }

    fn header(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .map(|session| session.http_header(RPC_PATH))
    }

    /// Sends `request` to the device at `address` and reads its answer.
    pub(crate) async fn call(
        &self,
        address: &Address,
        request: Request,
    ) -> Result<Answer, Failure> {
        let _turn = self.one_at_a_time.lock().await;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = Value::Object(request.frame(id, &self.src)).to_string();
        let url = address.url("http", RPC_PATH);
        let mut fresh_challenge = false;
        loop {
            let mut builder = self
                .client
                .post(&url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone());
            if let Some(header) = self.header() {
                builder = builder.header(AUTHORIZATION, header);
            }
            let mut response = builder.send().await.map_err(|e| request_error(&e))?;
            let status = response.status();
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
                    "{} answered HTTP {}",
                    request.method(),
                    status.as_u16()
                )));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| request_error(&e))? {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(Failure::Protocol(format!(
                        "{} answered too much",
                        request.method()
                    )));
                }
                bytes.extend_from_slice(&chunk);
            }
            let frame: Value = serde_json::from_slice(&bytes).map_err(|_| {
                Failure::Protocol(format!("{} did not answer JSON", request.method()))
            })?;
            return answer_of(&frame);
        }
    }
}
