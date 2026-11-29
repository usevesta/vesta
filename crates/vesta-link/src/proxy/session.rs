//! One-time login codes and the session cookie, as `local-session.md`
//! describes them for the hub: a code of 128 bits from the OS CSPRNG,
//! single use, valid for [`LOGIN_CODE_TTL`]; redeemed into a 256-bit
//! session held in an `HttpOnly; SameSite=Strict` cookie; both compared in
//! constant time.
//!
//! This is a copy of the small part of `vesta-hub`'s `auth.rs` the phone
//! needs (phones build without the hub). The two should become one shared
//! module later.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hyper::HeaderMap;
use hyper::header::COOKIE;
use subtle::ConstantTimeEq;

use crate::RandomError;

/// Name of the session cookie (the same as the hub's).
pub const SESSION_COOKIE: &str = "vesta_session";
/// Where a login code is redeemed: `GET /api/v1/session?code=…`. Answered
/// by the proxy itself, never forwarded to a home.
pub const LOGIN_PATH: &str = "/api/v1/session";
/// How long a login code stays valid.
pub const LOGIN_CODE_TTL: Duration = Duration::from_secs(60);

const LOGIN_CODE_BYTES: usize = 16;
const SESSION_ID_BYTES: usize = 32;
/// Unredeemed codes kept at once; issuing more drops the oldest.
const MAX_PENDING_CODES: usize = 8;
/// Sessions kept at once; a new one beyond this drops the oldest. A phone
/// has one WebView: a few are plenty.
const MAX_SESSIONS: usize = 8;

/// A one-time login code. `Debug` never prints it.
pub(crate) struct LoginCode {
    code: String,
}

impl LoginCode {
    /// The code itself (base64url, no padding).
    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        &self.code
    }

    /// Path and query that redeem it: `/api/v1/session?code=…`.
    pub fn login_path(&self) -> String {
        format!("{LOGIN_PATH}?code={}", self.code)
    }
}

impl fmt::Debug for LoginCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginCode(<redacted>)")
    }
}

struct PendingCode {
    secret: [u8; LOGIN_CODE_BYTES],
    expires: Instant,
}

#[derive(Default)]
struct Inner {
    codes: VecDeque<PendingCode>,
    sessions: VecDeque<[u8; SESSION_ID_BYTES]>,
}

/// Codes and sessions, in memory only. Ending them all is how switching
/// homes signs the WebView out.
#[derive(Default)]
pub(crate) struct Sessions {
    inner: Mutex<Inner>,
}

impl Sessions {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn issue_code(&self, now: Instant) -> Result<LoginCode, RandomError> {
        let mut secret = [0u8; LOGIN_CODE_BYTES];
        crate::os_random(&mut secret)?;
        let mut inner = self.lock();
        inner.codes.retain(|code| code.expires > now);
        while inner.codes.len() >= MAX_PENDING_CODES {
            inner.codes.pop_front();
        }
        inner.codes.push_back(PendingCode {
            secret,
            expires: now + LOGIN_CODE_TTL,
        });
        Ok(LoginCode {
            code: URL_SAFE_NO_PAD.encode(secret),
        })
    }

    /// Redeems `code` once; returns the new session id (base64url).
    pub(crate) fn redeem(&self, code: &str, now: Instant) -> Option<String> {
        let secret = decode::<LOGIN_CODE_BYTES>(code)?;
        let mut inner = self.lock();
        inner.codes.retain(|code| code.expires > now);
        // Compare against every pending code, without stopping early.
        let mut found = None;
        for (index, pending) in inner.codes.iter().enumerate() {
            if bool::from(pending.secret.ct_eq(&secret)) {
                found = Some(index);
            }
        }
        inner.codes.remove(found?);
        let mut id = [0u8; SESSION_ID_BYTES];
        if crate::os_random(&mut id).is_err() {
            tracing::error!("could not create a session");
            return None;
        }
        while inner.sessions.len() >= MAX_SESSIONS {
            inner.sessions.pop_front();
        }
        inner.sessions.push_back(id);
        Some(URL_SAFE_NO_PAD.encode(id))
    }

    /// Whether any `vesta_session` cookie in `headers` is a live session.
    pub(crate) fn check(&self, headers: &HeaderMap) -> bool {
        let inner = self.lock();
        let mut valid = false;
        for value in session_cookies(headers) {
            let Some(id) = decode::<SESSION_ID_BYTES>(value) else {
                continue;
            };
            for session in &inner.sessions {
                if bool::from(session.ct_eq(&id)) {
                    valid = true;
                }
            }
        }
        valid
    }

    /// Signs everyone out and forgets every code.
    pub(crate) fn end_all(&self) {
        let mut inner = self.lock();
        inner.codes.clear();
        inner.sessions.clear();
    }
}

/// The `Set-Cookie` value for a new session.
pub(crate) fn session_cookie(session: &str) -> String {
    format!("{SESSION_COOKIE}={session}; HttpOnly; SameSite=Strict; Path=/")
}

pub(crate) fn code_param(query: &str) -> Option<&str> {
    query.split('&').find_map(|pair| pair.strip_prefix("code="))
}

fn session_cookies(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(SESSION_COOKIE)?.strip_prefix('='))
}

fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    // Longest valid base64url text for N bytes; anything longer is garbage.
    if text.len() > N.div_ceil(3) * 4 {
        return None;
    }
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use hyper::header::HeaderValue;

    use super::*;

    fn cookie(session: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_str(&format!("theme=dark; {SESSION_COOKIE}={session}")).unwrap(),
        );
        headers
    }

    #[test]
    fn a_code_is_random_single_use_and_redacted() {
        let sessions = Sessions::default();
        let now = Instant::now();
        let a = sessions.issue_code(now).unwrap();
        let b = sessions.issue_code(now).unwrap();
        assert_ne!(a.as_str(), b.as_str());
        assert_eq!(a.as_str().len(), 22, "16 bytes, base64url without padding");
        assert!(!format!("{a:?}").contains(a.as_str()));
        assert_eq!(a.login_path(), format!("{LOGIN_PATH}?code={}", a.as_str()));

        let session = sessions.redeem(a.as_str(), now).unwrap();
        assert_eq!(session.len(), 43, "32 bytes, base64url without padding");
        assert_eq!(sessions.redeem(a.as_str(), now), None, "single use");
        assert!(sessions.check(&cookie(&session)));
        assert!(
            !sessions.check(&cookie(a.as_str())),
            "a code is not a session"
        );
    }

    #[test]
    fn a_code_expires() {
        let sessions = Sessions::default();
        let now = Instant::now();
        let late = sessions.issue_code(now).unwrap();
        let on_time = sessions.issue_code(now).unwrap();
        let almost = now + LOGIN_CODE_TTL - Duration::from_millis(1);
        assert!(sessions.redeem(on_time.as_str(), almost).is_some());
        assert_eq!(sessions.redeem(late.as_str(), now + LOGIN_CODE_TTL), None);
    }

    #[test]
    fn wrong_or_malformed_values_are_refused() {
        let sessions = Sessions::default();
        let now = Instant::now();
        let code = sessions.issue_code(now).unwrap();
        let long = "A".repeat(4096);
        for bad in ["", "x", "not base64!", long.as_str()] {
            assert_eq!(sessions.redeem(bad, now), None, "{bad:?}");
            assert!(!sessions.check(&cookie(bad)), "{bad:?}");
        }
        assert!(!sessions.check(&HeaderMap::new()));
        assert!(sessions.redeem(code.as_str(), now).is_some());
    }

    #[test]
    fn ending_all_signs_everyone_out() {
        let sessions = Sessions::default();
        let now = Instant::now();
        let pending = sessions.issue_code(now).unwrap();
        let code = sessions.issue_code(now).unwrap();
        let session = sessions.redeem(code.as_str(), now).unwrap();
        sessions.end_all();
        assert!(!sessions.check(&cookie(&session)));
        assert_eq!(sessions.redeem(pending.as_str(), now), None);
    }

    #[test]
    fn old_codes_and_sessions_are_dropped_beyond_the_limits() {
        let sessions = Sessions::default();
        let now = Instant::now();
        let first_code = sessions.issue_code(now).unwrap();
        for _ in 0..MAX_PENDING_CODES {
            sessions.issue_code(now).unwrap();
        }
        assert_eq!(sessions.redeem(first_code.as_str(), now), None);

        let code = sessions.issue_code(now).unwrap();
        let first = sessions.redeem(code.as_str(), now).unwrap();
        for _ in 0..MAX_SESSIONS {
            let code = sessions.issue_code(now).unwrap();
            sessions.redeem(code.as_str(), now).unwrap();
        }
        assert!(!sessions.check(&cookie(&first)));
    }
}
