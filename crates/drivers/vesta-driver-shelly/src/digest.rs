//! The devices' own password protection: HTTP digest authentication with
//! SHA-256 (RFC 7616), user `admin`, realm = the device's id.
//!
//! Source: "Authentication" in Shelly's Gen2+ API documentation
//! (<https://shelly-api-docs.shelly.cloud/gen2/General/Authentication>):
//!
//! - HTTP: the device answers `401` with
//!   `WWW-Authenticate: Digest qop="auth", realm="…", nonce="…", algorithm=SHA-256`;
//!   the client repeats the request with an `Authorization: Digest …`
//!   header, `ha2 = SHA256("POST:/rpc")`.
//! - WebSocket: the device answers a request frame with an error frame,
//!   `code` 401, whose `message` is a JSON object (`auth_type`, `nonce`,
//!   `realm`, `algorithm`); the client repeats it with an `auth` object in
//!   the frame, `ha2 = SHA256("dummy_method:dummy_uri")`.
//! - Both: `ha1 = SHA256("admin:<realm>:<password>")`,
//!   `response = SHA256("<ha1>:<nonce>:<nc>:<cnonce>:auth:<ha2>")`.
//! - Firmware 2.0.0 and later: a nonce may be reused (`nc` counting up)
//!   for an hour or 30 000 requests; then `stale=true` and a new nonce.
//!   Earlier firmware: numeric nonces, a new challenge every request. Both
//!   work here: the last nonce is reused, and a `401` brings a fresh one
//!   (one retry, never more: the device slows down guessers).
//!
//! The password is only ever used to compute `ha1`; it is never logged.

use std::fmt;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::Password;

/// The user name of every Shelly device.
pub(crate) const USER: &str = "admin";
const ALGORITHM: &str = "SHA-256";

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    hex
}

/// A nonce as the device sent it: a string (firmware 2.0.0 and later) or a
/// number (earlier). It goes back in the same form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Nonce {
    Text(String),
    Number(u64),
}

impl Nonce {
    fn as_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Number(number) => number.to_string(),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => Value::String(text.clone()),
            Self::Number(number) => Value::from(*number),
        }
    }
}

/// What a device asks a client to prove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Challenge {
    pub realm: String,
    pub nonce: Nonce,
    /// Echoed back when present (RFC 7616; Shelly sends none).
    pub opaque: Option<String>,
    /// The nonce expired, the password was right.
    pub stale: bool,
}

/// Why a challenge cannot be answered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ChallengeError {
    #[error("the device asked for a password in a way this driver does not know")]
    Unreadable,
    #[error("the device asked for a password with another algorithm than SHA-256")]
    Algorithm,
}

/// Splits `k=v, k="v, with comma", …` (RFC 7235 auth-params).
fn params(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let Some((key, after)) = rest.split_once('=') else {
            break;
        };
        let key = key
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let after = after.trim_start();
        let (value, remaining) = if let Some(quoted) = after.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end = quoted.len();
            while let Some((index, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, escaped)) = chars.next() {
                            value.push(escaped);
                        }
                    }
                    '"' => {
                        end = index + 1;
                        break;
                    }
                    other => value.push(other),
                }
            }
            (value, quoted.get(end..).unwrap_or(""))
        } else {
            match after.find(',') {
                Some(comma) => (
                    after.get(..comma).unwrap_or("").trim().to_owned(),
                    after.get(comma..).unwrap_or(""),
                ),
                None => (after.trim().to_owned(), ""),
            }
        };
        out.push((key, value));
        rest = remaining.trim_start().trim_start_matches(',').trim_start();
    }
    out
}

fn check_algorithm(algorithm: Option<&str>) -> Result<(), ChallengeError> {
    match algorithm {
        None => Ok(()),
        Some(algorithm) if algorithm.eq_ignore_ascii_case(ALGORITHM) => Ok(()),
        Some(_) => Err(ChallengeError::Algorithm),
    }
}

impl Challenge {
    /// From an HTTP `WWW-Authenticate` header (`Digest …`).
    pub(crate) fn from_header(header: &str) -> Result<Self, ChallengeError> {
        let header = header.trim();
        let scheme_end = header.find(char::is_whitespace).unwrap_or(header.len());
        let (scheme, rest) = header.split_at(scheme_end);
        if !scheme.eq_ignore_ascii_case("digest") {
            return Err(ChallengeError::Unreadable);
        }
        let params = params(rest);
        let get = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        check_algorithm(get("algorithm"))?;
        if let Some(qop) = get("qop")
            && !qop.split(',').any(|option| option.trim() == "auth")
        {
            return Err(ChallengeError::Unreadable);
        }
        Ok(Self {
            realm: get("realm").ok_or(ChallengeError::Unreadable)?.to_owned(),
            nonce: Nonce::Text(get("nonce").ok_or(ChallengeError::Unreadable)?.to_owned()),
            opaque: get("opaque").map(str::to_owned),
            stale: get("stale").is_some_and(|stale| stale.eq_ignore_ascii_case("true")),
        })
    }

    /// From the `message` of a WebSocket error frame with code 401, a JSON
    /// object in a string.
    pub(crate) fn from_ws_message(message: &str) -> Result<Self, ChallengeError> {
        let value: Value = serde_json::from_str(message).map_err(|_| ChallengeError::Unreadable)?;
        if value
            .get("auth_type")
            .and_then(Value::as_str)
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("digest"))
        {
            return Err(ChallengeError::Unreadable);
        }
        check_algorithm(value.get("algorithm").and_then(Value::as_str))?;
        let nonce = match value.get("nonce") {
            Some(Value::String(text)) => Nonce::Text(text.clone()),
            Some(Value::Number(number)) => {
                Nonce::Number(number.as_u64().ok_or(ChallengeError::Unreadable)?)
            }
            _ => return Err(ChallengeError::Unreadable),
        };
        Ok(Self {
            realm: value
                .get("realm")
                .and_then(Value::as_str)
                .ok_or(ChallengeError::Unreadable)?
                .to_owned(),
            nonce,
            opaque: None,
            stale: value.get("stale").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// A password with the challenge it answers and how often its nonce was
/// used. One per channel.
pub(crate) struct Session {
    ha1: String,
    challenge: Challenge,
    count: u32,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("realm", &self.challenge.realm)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

/// What one authenticated request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proof {
    pub nc: String,
    pub cnonce: u32,
    pub response: String,
}

/// `ha1` of the documentation: `SHA256("admin:<realm>:<password>")`.
pub(crate) fn ha1(user: &str, realm: &str, password: &str) -> String {
    sha256_hex(&format!("{user}:{realm}:{password}"))
}

/// `response = SHA256(ha1:nonce:nc:cnonce:auth:ha2)`, `ha2 = SHA256(method:uri)`.
pub(crate) fn response(
    ha1: &str,
    nonce: &str,
    nc: &str,
    cnonce: &str,
    method: &str,
    uri: &str,
) -> String {
    let ha2 = sha256_hex(&format!("{method}:{uri}"));
    sha256_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"))
}

fn random_cnonce() -> u32 {
    let mut bytes = [0u8; 4];
    // A client nonce only needs to differ between requests; the fallback
    // still does (the count is part of the response too).
    if getrandom::fill(&mut bytes).is_err() {
        return 0x5eed_0001;
    }
    u32::from_le_bytes(bytes)
}

impl Session {
    pub(crate) fn new(password: &Password, challenge: Challenge) -> Self {
        Self {
            ha1: ha1(USER, &challenge.realm, password.expose()),
            challenge,
            count: 0,
        }
    }

    /// The next proof for `method` and `uri` (counting the nonce's uses).
    fn prove(&mut self, method: &str, uri: &str) -> Proof {
        self.count = self.count.saturating_add(1);
        let nc = format!("{:08x}", self.count);
        let cnonce = random_cnonce();
        let response = response(
            &self.ha1,
            &self.challenge.nonce.as_text(),
            &nc,
            &cnonce.to_string(),
            method,
            uri,
        );
        Proof {
            nc,
            cnonce,
            response,
        }
    }

    /// An `Authorization` header for `POST` to `uri`.
    pub(crate) fn http_header(&mut self, uri: &str) -> String {
        let proof = self.prove("POST", uri);
        let mut header = format!(
            "Digest username=\"{USER}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", \
             algorithm={ALGORITHM}, response=\"{}\", qop=auth, nc={}, cnonce=\"{}\"",
            quote(&self.challenge.realm),
            quote(&self.challenge.nonce.as_text()),
            proof.response,
            proof.nc,
            proof.cnonce,
        );
        if let Some(opaque) = &self.challenge.opaque {
            header.push_str(&format!(", opaque=\"{}\"", quote(opaque)));
        }
        header
    }

    /// The `auth` object of a WebSocket request frame.
    pub(crate) fn ws_auth(&mut self) -> Value {
        let proof = self.prove("dummy_method", "dummy_uri");
        json!({
            "realm": self.challenge.realm,
            "username": USER,
            "nonce": self.challenge.nonce.to_json(),
            "cnonce": proof.cnonce,
            "nc": proof.nc,
            "response": proof.response,
            "algorithm": ALGORITHM,
        })
    }
}

/// Escapes `"` and `\` for a quoted header value.
fn quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// What the device checks, for the mocked device in tests: the fields of an
/// `Authorization: Digest …` header.
#[cfg(any(test, feature = "mock"))]
pub(crate) fn header_fields(header: &str) -> Option<std::collections::HashMap<String, String>> {
    let rest = header.trim().strip_prefix("Digest")?;
    Some(params(rest).into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7616, section 3.9.1, "Example with SHA-256 and MD5": the SHA-256
    /// response for user "Mufasa", password "Circle of Life", a GET of
    /// `/dir/index.html`.
    #[test]
    fn matches_the_rfc_example() {
        let challenge = Challenge::from_header(
            "Digest realm=\"http-auth@example.org\", qop=\"auth, auth-int\", algorithm=SHA-256, \
             nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", \
             opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\"",
        )
        .unwrap();
        assert_eq!(challenge.realm, "http-auth@example.org");
        assert_eq!(
            challenge.opaque.as_deref(),
            Some("FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS")
        );
        let ha1 = ha1("Mufasa", &challenge.realm, "Circle of Life");
        assert_eq!(
            response(
                &ha1,
                &challenge.nonce.as_text(),
                "00000001",
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
                "GET",
                "/dir/index.html",
            ),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
    }

    /// The challenges of Shelly's "Authentication" page, current and legacy.
    #[test]
    fn reads_the_documented_challenges() {
        let http = Challenge::from_header(
            "Digest qop=\"auth\", realm=\"shellypro4pm-000000000001\", nonce=\"AAAAAABnbm9uY2U=\", algorithm=SHA-256",
        )
        .unwrap();
        assert_eq!(http.realm, "shellypro4pm-000000000001");
        assert_eq!(http.nonce, Nonce::Text("AAAAAABnbm9uY2U=".to_owned()));
        assert!(!http.stale);
        let legacy_http = Challenge::from_header(
            "Digest qop=\"auth\", realm=\"shellypro4pm-000000000001\", nonce=\"60dc59c6\", algorithm=SHA-256",
        )
        .unwrap();
        assert_eq!(legacy_http.nonce, Nonce::Text("60dc59c6".to_owned()));
        let stale = Challenge::from_header(
            "Digest qop=\"auth\", realm=\"r\", nonce=\"n2\", algorithm=SHA-256, stale=true",
        )
        .unwrap();
        assert!(stale.stale);

        let ws = Challenge::from_ws_message(
            "{\"auth_type\": \"digest\", \"nonce\": \"AAAAAABnbm9uY2U=\", \"realm\": \"shellypro4pm-000000000001\", \"algorithm\": \"SHA-256\"}",
        )
        .unwrap();
        assert_eq!(ws.realm, "shellypro4pm-000000000001");
        let legacy_ws = Challenge::from_ws_message(
            "{\"auth_type\": \"digest\", \"nonce\": 1625053638, \"nc\": 1, \"realm\": \"shellypro4pm-000000000001\", \"algorithm\": \"SHA-256\"}",
        )
        .unwrap();
        assert_eq!(legacy_ws.nonce, Nonce::Number(1_625_053_638));

        for bad in [
            "Basic realm=\"x\"",
            "Digest realm=\"x\"",
            "Digest nonce=\"n\"",
            "Digest realm=\"x\", nonce=\"n\", algorithm=MD5",
            "Digest realm=\"x\", nonce=\"n\", qop=\"auth-int\"",
        ] {
            assert!(Challenge::from_header(bad).is_err(), "{bad}");
        }
        assert!(Challenge::from_ws_message("not json").is_err());
        assert!(Challenge::from_ws_message("{\"realm\": \"x\"}").is_err());
    }

    /// The documentation's own recipes, step by step.
    #[test]
    fn proofs_follow_the_documented_formula() {
        let password = Password::new("mysecretpassword");
        let challenge = Challenge::from_ws_message(
            "{\"auth_type\": \"digest\", \"nonce\": \"AAAAAABnbm9uY2U=\", \"realm\": \"shellypro4pm-000000000001\", \"algorithm\": \"SHA-256\"}",
        )
        .unwrap();
        let mut session = Session::new(&password, challenge);
        let ha1 = sha256_hex("admin:shellypro4pm-000000000001:mysecretpassword");

        let first = session.ws_auth();
        assert_eq!(first["username"], "admin");
        assert_eq!(first["realm"], "shellypro4pm-000000000001");
        assert_eq!(first["nonce"], "AAAAAABnbm9uY2U=");
        assert_eq!(first["algorithm"], "SHA-256");
        assert_eq!(first["nc"], "00000001");
        let cnonce = first["cnonce"].as_u64().unwrap().to_string();
        let ha2 = sha256_hex("dummy_method:dummy_uri");
        assert_eq!(
            first["response"],
            sha256_hex(&format!(
                "{ha1}:AAAAAABnbm9uY2U=:00000001:{cnonce}:auth:{ha2}"
            ))
        );
        // The nonce is reused, the count goes up.
        assert_eq!(session.ws_auth()["nc"], "00000002");

        let header = session.http_header("/rpc");
        let fields = header_fields(&header).unwrap();
        assert_eq!(fields["username"], "admin");
        assert_eq!(fields["uri"], "/rpc");
        assert_eq!(fields["qop"], "auth");
        assert_eq!(fields["nc"], "00000003");
        assert_eq!(fields["algorithm"], "SHA-256");
        let ha2 = sha256_hex("POST:/rpc");
        assert_eq!(
            fields["response"],
            sha256_hex(&format!(
                "{ha1}:AAAAAABnbm9uY2U=:00000003:{}:auth:{ha2}",
                fields["cnonce"]
            ))
        );
        assert!(!header.contains("mysecretpassword"));
        assert!(!format!("{session:?}").contains("mysecretpassword"));

        // A numeric (legacy) nonce goes back as a number.
        let legacy = Challenge::from_ws_message(
            "{\"auth_type\": \"digest\", \"nonce\": 1625053638, \"realm\": \"r\", \"algorithm\": \"SHA-256\"}",
        )
        .unwrap();
        assert_eq!(
            Session::new(&password, legacy).ws_auth()["nonce"],
            1_625_053_638
        );
    }
}
