//! The app's service, for one thing only: reading, once, the devices of
//! the account that just signed in (names, kinds, data points and local
//! keys). Controlling devices never goes through here.
//!
//! The requests this module can send are a closed list:
//!
//! | Request | When |
//! |---|---|
//! | `POST /v1.0/m/life/home-assistant/qrcode/tokens?clientid=…&usercode=…&schema=…` | the person typed their code: a code to scan |
//! | `GET /v1.0/m/life/home-assistant/qrcode/tokens/{token}?clientid=…&usercode=…` | was it scanned? |
//! | `GET /v1.0/m/life/users/homes` | signed in: the account's homes |
//! | `GET /v1.0/m/life/ha/home/devices` (`homeId`) | the devices of one home, with local keys |
//! | `GET /v1.0/m/life/devices/{id}/status` | one device's data points (number → code, type, range) |
//! | `POST /v1.0/m/token/terminal/expire` | done: sign out, so the session ends at the service too |
//!
//! The first two go to the service's sign-in address; the others to the
//! regional address the sign-in names, signed and encrypted as
//! [`super::seal`] describes. There is no way to reach the service's other
//! endpoints (commands, scenes, streams, …) from here.
//!
//! Nothing here logs or prints what the person typed, tokens, local keys
//! or device IDs.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{CONTENT_TYPE, HeaderValue};
use reqwest::{Method, RequestBuilder, Url};
use serde_json::{Value, json};
use vesta_core::DriverError;

use super::seal;
use crate::config::DataPoint;

/// Where sign-ins start (the SDK's `URL_PATH`).
pub(crate) const LOGIN_BASE: &str = "https://apigw.iotbing.com";
const QR_TOKENS: &str = "/v1.0/m/life/home-assistant/qrcode/tokens";
const HOMES: &str = "/v1.0/m/life/users/homes";
const HOME_DEVICES: &str = "/v1.0/m/life/ha/home/devices";
const SIGN_OUT: &str = "/v1.0/m/token/terminal/expire";
/// Largest answer we accept (a long device list stays far below).
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// At most this many homes of one account are read, and this many devices
/// in all (and from one home's answer); the rest are left out.
pub(crate) const MAX_HOMES: usize = 16;
pub(crate) const MAX_DEVICES: usize = 256;
/// Names from the account are cut to this many characters.
pub(crate) const MAX_NAME_CHARS: usize = 64;

/// Domains the signed-in account's regional address may be under. A
/// sign-in answer naming anything else is refused, so the session's token
/// and signature only ever go to the service itself.
const SERVICE_DOMAINS: [&str; 5] = [
    // The only host the SDK source names: `URL_PATH` in
    // `tuya_sharing/user.py` (`apigw.iotbing.com`).
    "iotbing.com",
    // Not in the SDK source (it takes whatever `endpoint` the sign-in
    // answers): the domains of Tuya's data centres as Tuya's public
    // developer documentation lists its cloud endpoints (China, America,
    // Europe, India). Unverified against a real sign-in answer; an address
    // outside this list fails the sign-in and is named in the Hub's log.
    "tuyacn.com",
    "tuyaus.com",
    "tuyaeu.com",
    "tuyain.com",
];

/// Where a session's requests may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The service's own domains, over HTTPS on port 443.
    Service,
    /// A mock on this machine, over plain HTTP. Exists in test builds
    /// only: nothing in a released build can choose it.
    #[cfg(test)]
    Loopback,
}

/// The regional address of a sign-in answer, when `reach` allows it.
fn regional_address(text: &str, reach: Reach) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    let bare = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(url.path(), "" | "/");
    let host = url.host_str()?;
    let allowed = match reach {
        // The default port only (an explicit `:443` reads as none); a
        // name under one of the service's domains, never an IP address.
        Reach::Service => {
            url.scheme() == "https"
                && url.port().is_none()
                && host.parse::<std::net::IpAddr>().is_err()
                && SERVICE_DOMAINS.iter().any(|domain| {
                    host == *domain
                        || host
                            .strip_suffix(domain)
                            .is_some_and(|rest| rest.ends_with('.'))
                })
        }
        #[cfg(test)]
        Reach::Loopback => url.scheme() == "http" && host == "127.0.0.1",
    };
    (bare && allowed).then_some(url)
}

/// Characters that show as nothing or change the direction of text.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// A name from the account, fit to show: no control or invisible
/// characters, single spaces, at most [`MAX_NAME_CHARS`] characters.
fn clean_name(raw: &str) -> String {
    let mut name = String::new();
    for c in raw.chars().filter(|c| !is_invisible(*c)) {
        let c = if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        };
        if c == ' ' && (name.is_empty() || name.ends_with(' ')) {
            continue;
        }
        name.push(c);
    }
    let name: String = name.chars().take(MAX_NAME_CHARS).collect();
    name.trim_end().to_owned()
}

/// Environment variables the registration is read from.
pub const ENV_CLIENT_ID: &str = "VESTA_TUYA_CLIENT_ID";
pub const ENV_SCHEMA: &str = "VESTA_TUYA_SCHEMA";

/// Letters, digits and a few separators: safe in a URL path and a header.
/// Never only dots: `.` and `..` would change the path of a request.
fn is_plain(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text.bytes().any(|b| b != b'.')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// What Tuya issues to each project that uses this sign-in: a client ID
/// and the "schema" of its codes. VESTA has none of its own yet and ships
/// none; see the module docs of [`crate::account`].
#[derive(Clone, PartialEq, Eq)]
pub struct Registration {
    client_id: String,
    schema: String,
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Registration(<redacted>)")
    }
}

impl Registration {
    /// `None` unless both are plain identifiers.
    pub fn new(client_id: &str, schema: &str) -> Option<Self> {
        let (client_id, schema) = (client_id.trim(), schema.trim());
        (is_plain(client_id, 128) && is_plain(schema, 128)).then(|| Self {
            client_id: client_id.to_owned(),
            schema: schema.to_owned(),
        })
    }

    /// From [`ENV_CLIENT_ID`] and [`ENV_SCHEMA`]; `None` when either is
    /// missing or not usable.
    pub fn from_env() -> Option<Self> {
        let client_id = std::env::var(ENV_CLIENT_ID).ok()?;
        let schema = std::env::var(ENV_SCHEMA).ok()?;
        Self::new(&client_id, &schema)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApiError {
    /// No internet, or the service did not answer in time.
    Offline,
    /// The service said no (`success: false`); its code, for the log.
    Refused(String),
    /// An answer that is not what the SDK documents.
    Unexpected(&'static str),
}

/// A signed-in session. Lives in memory for the length of one sign-in.
pub(crate) struct Login {
    endpoint: Url,
    access_token: String,
    refresh_token: String,
    terminal_id: String,
}

impl std::fmt::Debug for Login {
    /// Never the tokens.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login(<redacted>)")
    }
}

/// One device of the account.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CloudDevice {
    pub id: String,
    pub name: String,
    pub local_key: String,
    pub category: String,
    /// Reached through another device (a gateway), not on the network by
    /// itself.
    pub sub: bool,
}

impl std::fmt::Debug for CloudDevice {
    /// Neither the key nor the ID.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudDevice")
            .field("category", &self.category)
            .field("sub", &self.sub)
            .finish_non_exhaustive()
    }
}

/// A number or a string, as text (IDs come as either).
fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// What checking the code to scan says.
pub(crate) enum Scanned {
    /// Scanned and confirmed: the session.
    Yes(Login),
    /// Not, or not yet: the service's refusal code. The SDK documents no
    /// codes, so this cannot tell "not yet" from "expired" or "declined".
    No(String),
}

/// The scanned sign-in from the answer's `result`.
fn parse_login(result: &Value, reach: Reach) -> Result<Login, ApiError> {
    let field = |name: &str| {
        result
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .ok_or(ApiError::Unexpected("the sign-in answer misses a field"))
    };
    let named = field("endpoint")?;
    let Some(endpoint) = regional_address(named, reach) else {
        // Only a plain host name is worth a log line.
        let host = Url::parse(named)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .filter(|host| is_plain(host, 100))
            .unwrap_or_else(|| "unreadable".to_owned());
        tracing::warn!(
            host,
            "the sign-in answer names an address that is not the service's; not used"
        );
        return Err(ApiError::Unexpected(
            "the sign-in answer names no usable address",
        ));
    };
    Ok(Login {
        endpoint,
        access_token: field("access_token")?.to_owned(),
        refresh_token: field("refresh_token")?.to_owned(),
        terminal_id: result
            .get("terminal_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

/// The account's homes (`ownerId` of each), from the answer's `result`.
pub(crate) fn parse_homes(result: &Value) -> Result<Vec<String>, ApiError> {
    let homes = result
        .as_array()
        .ok_or(ApiError::Unexpected("the homes are not a list"))?;
    Ok(homes
        .iter()
        .filter_map(|home| home.get("ownerId").and_then(text_of))
        .filter(|id| is_plain(id, 64))
        .take(MAX_HOMES)
        .collect())
}

/// The devices of one home, from the answer's `result`. Entries without a
/// usable ID are left out.
pub(crate) fn parse_devices(result: &Value) -> Result<Vec<CloudDevice>, ApiError> {
    let devices = result
        .as_array()
        .ok_or(ApiError::Unexpected("the devices are not a list"))?;
    let text = |device: &Value, name: &str| {
        device
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    Ok(devices
        .iter()
        .filter_map(|device| {
            let id = text(device, "id");
            is_plain(&id, 64).then(|| CloudDevice {
                id,
                name: clean_name(&text(device, "name")),
                local_key: text(device, "local_key"),
                category: Some(text(device, "category"))
                    .filter(|category| is_plain(category, 32))
                    .unwrap_or_default(),
                sub: device.get("sub").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .take(MAX_DEVICES)
        .collect())
}

/// `Boolean`, `Integer`, … whatever the letter case of the answer.
fn capitalized(kind: &str) -> String {
    let mut chars = kind.trim().chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect(),
        None => String::new(),
    }
}

/// A device's data points by DP number, from the answer's `result`
/// (`dpStatusRelationDTOS`).
///
/// Only data points the device reports as they are (`valueConvert:
/// "default"`, `supportLocal: true`) are kept: for the others the code,
/// type and range describe a converted value, not what the device says on
/// the home network. Whole-number data points without a readable range
/// are left out too, so a scale is never guessed.
pub(crate) fn parse_data_points(result: &Value) -> BTreeMap<String, DataPoint> {
    let mut mapping = BTreeMap::new();
    let Some(relations) = result.get("dpStatusRelationDTOS").and_then(Value::as_array) else {
        return mapping;
    };
    for relation in relations {
        let local = relation.get("supportLocal").and_then(Value::as_bool) == Some(true);
        let plain = relation.get("valueConvert").and_then(Value::as_str) == Some("default");
        let dp = relation
            .get("dpId")
            .and_then(text_of)
            .filter(|dp| dp.parse::<u16>().is_ok());
        let code = relation
            .get("statusCode")
            .and_then(Value::as_str)
            .filter(|code| !code.is_empty());
        let (true, true, Some(dp), Some(code)) = (local, plain, dp, code) else {
            continue;
        };
        let kind = capitalized(
            relation
                .get("valueType")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        // `valueDesc` is JSON in a string.
        let values = match relation.get("valueDesc") {
            Some(Value::String(text)) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(Value::is_object),
            Some(Value::Object(map)) => Some(Value::Object(map.clone())),
            _ => None,
        };
        if kind == "Integer" && values.is_none() {
            continue;
        }
        mapping.insert(
            dp,
            DataPoint {
                code: code.to_owned(),
                kind,
                values: values.unwrap_or_else(|| json!({})),
            },
        );
    }
    mapping
}

/// The TLS set-up: ring, Mozilla's roots, TLS 1.2+ (as the other driver
/// that uses an internet service does).
fn tls_config() -> Result<rustls::ClientConfig, DriverError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| DriverError::InvalidConfig(format!("cannot set up TLS: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(config)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default()
}

fn offline_or(error: &reqwest::Error) -> ApiError {
    if error.is_timeout() || error.is_connect() || error.is_request() {
        ApiError::Offline
    } else {
        ApiError::Unexpected("the answer could not be read")
    }
}

/// `true`, or the service's refusal.
fn accepted(envelope: &Value) -> Result<(), ApiError> {
    if envelope.get("success").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    // Only the code: the message is free text from the service.
    let code = envelope
        .get("code")
        .and_then(text_of)
        .filter(|code| is_plain(code, 32))
        .unwrap_or_else(|| "unknown".to_owned());
    Err(ApiError::Refused(code))
}

/// The app's service, for one project's registration.
pub(crate) struct Api {
    registration: Registration,
    login_base: String,
    reach: Reach,
    client: reqwest::Client,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api").finish_non_exhaustive()
    }
}

impl Api {
    /// The real service: HTTPS only, [`LOGIN_BASE`] and the service's own
    /// regional addresses.
    pub(crate) fn new(registration: Registration, timeout: Duration) -> Result<Self, DriverError> {
        Self::build(registration, LOGIN_BASE, Reach::Service, timeout)
    }

    /// A mock on loopback (`http://127.0.0.1:<port>`). Test builds only.
    #[cfg(test)]
    pub(crate) fn for_mock(
        registration: Registration,
        base: &str,
        timeout: Duration,
    ) -> Result<Self, DriverError> {
        Self::build(registration, base, Reach::Loopback, timeout)
    }

    fn build(
        registration: Registration,
        login_base: &str,
        reach: Reach,
        timeout: Duration,
    ) -> Result<Self, DriverError> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config()?)
            .https_only(reach == Reach::Service)
            .timeout(timeout)
            .connect_timeout(timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("vesta")
            .build()
            .map_err(|e| {
                DriverError::InvalidConfig(format!("cannot create the HTTP client: {e}"))
            })?;
        Ok(Self {
            registration,
            login_base: login_base.trim_end_matches('/').to_owned(),
            reach,
            client,
        })
    }

    /// Sends, and reads the answer's JSON.
    async fn send(&self, request: RequestBuilder) -> Result<Value, ApiError> {
        // Errors are reduced to a kind: their text could hold the URL.
        let mut response = request.send().await.map_err(|error| offline_or(&error))?;
        if !response.status().is_success() {
            return Err(if response.status().is_server_error() {
                ApiError::Offline
            } else {
                ApiError::Unexpected("the service refused the request")
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| offline_or(&error))? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(ApiError::Unexpected("the service answered too much"));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| ApiError::Unexpected("the answer is not JSON"))
    }

    fn login_url(&self, token: Option<&str>) -> Result<Url, ApiError> {
        let mut text = format!("{}{QR_TOKENS}", self.login_base);
        if let Some(token) = token {
            text.push('/');
            text.push_str(token);
        }
        Url::parse(&text).map_err(|_| ApiError::Unexpected("the sign-in address is not valid"))
    }

    /// Asks for a code to scan for the account with this user code. The
    /// answer is the token the code carries.
    pub(crate) async fn qr_token(&self, user_code: &str) -> Result<String, ApiError> {
        let mut url = self.login_url(None)?;
        url.query_pairs_mut()
            .append_pair("clientid", &self.registration.client_id)
            .append_pair("usercode", user_code)
            .append_pair("schema", &self.registration.schema);
        let envelope = self.send(self.client.post(url)).await?;
        accepted(&envelope)?;
        envelope
            .get("result")
            .and_then(|result| result.get("qrcode"))
            .and_then(Value::as_str)
            .filter(|token| is_plain(token, 256))
            .map(str::to_owned)
            .ok_or(ApiError::Unexpected("no code to scan in the answer"))
    }

    /// Whether the code was scanned and confirmed. Until then the service
    /// answers `success: false` with a code ([`Scanned::No`]).
    pub(crate) async fn login_result(
        &self,
        token: &str,
        user_code: &str,
        timeout: Duration,
    ) -> Result<Scanned, ApiError> {
        if !is_plain(token, 256) {
            return Err(ApiError::Unexpected("no code to scan"));
        }
        let mut url = self.login_url(Some(token))?;
        url.query_pairs_mut()
            .append_pair("clientid", &self.registration.client_id)
            .append_pair("usercode", user_code);
        let envelope = self.send(self.client.get(url).timeout(timeout)).await?;
        match accepted(&envelope) {
            Ok(()) => {}
            Err(ApiError::Refused(code)) => return Ok(Scanned::No(code)),
            Err(other) => return Err(other),
        }
        let result = envelope
            .get("result")
            .ok_or(ApiError::Unexpected("the sign-in answer is empty"))?;
        parse_login(result, self.reach).map(Scanned::Yes)
    }

    /// One signed, encrypted request to the signed-in account's regional
    /// address. Returns the opened `result`.
    async fn signed(
        &self,
        login: &Login,
        method: Method,
        path: &str,
        query: Option<Value>,
        body: Option<Value>,
    ) -> Result<Value, ApiError> {
        const SEAL: ApiError = ApiError::Unexpected("the request could not be sealed");
        let request_id = seal::request_id().map_err(|_| SEAL)?;
        let hash_key = seal::hash_key(&request_id, &login.refresh_token);
        let secret = seal::secret(&request_id, &hash_key);
        let sealed = |value: Option<Value>| -> Result<String, ApiError> {
            match value {
                Some(value) => {
                    let nonce = seal::nonce().map_err(|_| SEAL)?;
                    seal::encrypt(&value.to_string(), &secret, &nonce).map_err(|_| SEAL)
                }
                None => Ok(String::new()),
            }
        };
        let (query, body) = (sealed(query)?, sealed(body)?);
        let time = now_ms().to_string();
        let sign = seal::sign(
            &hash_key,
            &[
                ("X-appKey", &self.registration.client_id),
                ("X-requestId", &request_id),
                ("X-sid", ""),
                ("X-time", &time),
                ("X-token", &login.access_token),
            ],
            &query,
            &body,
        );

        let mut url = login
            .endpoint
            .join(path)
            .map_err(|_| ApiError::Unexpected("the request address is not valid"))?;
        if !query.is_empty() {
            url.query_pairs_mut().append_pair("encdata", &query);
        }
        let header = |value: &str, sensitive: bool| {
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| ApiError::Unexpected("a value does not fit a header"))?;
            value.set_sensitive(sensitive);
            Ok::<_, ApiError>(value)
        };
        let mut request = self
            .client
            .request(method, url)
            .header("X-appKey", header(&self.registration.client_id, false)?)
            .header("X-requestId", header(&request_id, false)?)
            .header("X-sid", HeaderValue::from_static(""))
            .header("X-time", header(&time, false)?)
            .header("X-token", header(&login.access_token, true)?)
            .header("X-sign", header(&sign, true)?);
        if !body.is_empty() {
            request = request
                .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .body(json!({ "encdata": body }).to_string());
        }
        let envelope = self.send(request).await?;
        accepted(&envelope)?;
        match envelope.get("result") {
            Some(Value::String(result)) if !result.is_empty() => {
                let plain = seal::decrypt(result, &secret)
                    .map_err(|_| ApiError::Unexpected("the answer could not be opened"))?;
                // Usually JSON; a bare word otherwise.
                Ok(serde_json::from_slice(&plain).unwrap_or(Value::Null))
            }
            _ => Ok(Value::Null),
        }
    }

    /// The account's homes.
    pub(crate) async fn homes(&self, login: &Login) -> Result<Vec<String>, ApiError> {
        let result = self.signed(login, Method::GET, HOMES, None, None).await?;
        parse_homes(&result)
    }

    /// The devices of one home.
    pub(crate) async fn home_devices(
        &self,
        login: &Login,
        home: &str,
    ) -> Result<Vec<CloudDevice>, ApiError> {
        let query = json!({ "homeId": home });
        let result = self
            .signed(login, Method::GET, HOME_DEVICES, Some(query), None)
            .await?;
        parse_devices(&result)
    }

    /// One device's data points.
    pub(crate) async fn data_points(
        &self,
        login: &Login,
        device_id: &str,
    ) -> Result<BTreeMap<String, DataPoint>, ApiError> {
        if !is_plain(device_id, 64) {
            return Err(ApiError::Unexpected("not a device ID"));
        }
        let path = format!("/v1.0/m/life/devices/{device_id}/status");
        let result = self.signed(login, Method::GET, &path, None, None).await?;
        Ok(parse_data_points(&result))
    }

    /// Ends the session at the service. VESTA keeps nothing of it either
    /// way.
    pub(crate) async fn sign_out(&self, login: &Login) -> Result<(), ApiError> {
        let body = json!({
            "accessToken": login.access_token,
            "terminalId": login.terminal_id,
        });
        self.signed(login, Method::POST, SIGN_OUT, None, Some(body))
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registration_is_two_plain_identifiers_and_never_printed() {
        let registration = Registration::new(" fake-client-id ", "fakeschema").unwrap();
        assert_eq!(registration.client_id, "fake-client-id");
        assert!(!format!("{registration:?}").contains("fake"));
        for (client_id, schema) in [("", "x"), ("x", ""), ("a b", "x"), ("x", "a/b"), ("x", "é")] {
            assert!(Registration::new(client_id, schema).is_none());
        }
        // Nothing that could walk up a request's path.
        for dots in [".", "..", "..."] {
            assert!(!is_plain(dots, 64), "{dots}");
            assert!(Registration::new(dots, "x").is_none());
        }
        assert!(is_plain("a..b", 64) && is_plain(".well-known", 64));
        assert!(Registration::new(&"x".repeat(129), "x").is_none());
    }

    #[test]
    fn reads_the_scanned_sign_in() {
        // The fields Home Assistant reads from the SDK's `login_result`.
        let result = json!({
            "access_token": "fake-access", "refresh_token": "fake-refresh", "expire_time": 7200,
            "uid": "fake-uid", "terminal_id": "fake-terminal", "username": "someone",
            "endpoint": "https://apigw.tuyaeu.com"
        });
        let login = parse_login(&result, Reach::Service).unwrap();
        assert_eq!(login.endpoint.as_str(), "https://apigw.tuyaeu.com/");
        assert_eq!(login.terminal_id, "fake-terminal");
        let shown = format!("{login:?}");
        assert!(
            !shown.contains("fake") && !shown.contains("tuyaeu"),
            "{shown}"
        );
        let with = |endpoint: &str, reach: Reach| {
            let mut answer = result.clone();
            answer["endpoint"] = json!(endpoint);
            parse_login(&answer, reach).is_ok()
        };

        // The token only ever goes to the service's own names, over HTTPS
        // on the usual port.
        for endpoint in [
            "https://apigw.tuyaus.com/",
            "https://apigw.iotbing.com:443",
            "https://APIGW.TuyaCN.com",
            "https://a.b.tuyain.com",
            "https://iotbing.com",
        ] {
            assert!(with(endpoint, Reach::Service), "{endpoint}");
        }
        for endpoint in [
            // Someone else's host, however it is dressed up.
            "https://service.example",
            "https://tuyaeu.com.service.example",
            "https://nottuyaeu.com",
            "https://apigw.tuyaeu.com.",
            "https://localhost",
            // Addresses instead of names: internet, home network, itself.
            "https://198.51.100.7",
            "https://192.168.0.10",
            "https://127.0.0.1",
            "https://2130706433",
            "https://[::1]",
            // Another port, plain HTTP, another scheme.
            "https://apigw.tuyaeu.com:8443",
            "https://apigw.tuyaeu.com:80",
            "http://apigw.tuyaeu.com",
            "ftp://apigw.tuyaeu.com",
            // Credentials, a path, parameters.
            "https://user:pass@apigw.tuyaeu.com",
            "https://user@apigw.tuyaeu.com",
            "https://apigw.tuyaeu.com/somewhere",
            "https://apigw.tuyaeu.com/?a=b",
            "https://apigw.tuyaeu.com/#part",
            // What the tests' mock uses.
            "http://127.0.0.1:9",
            "apigw.tuyaeu.com",
            "",
        ] {
            assert!(!with(endpoint, Reach::Service), "{endpoint}");
        }
        // The mock: this machine only, and only in test builds (the
        // variant does not exist otherwise).
        assert!(with("http://127.0.0.1:9", Reach::Loopback));
        for endpoint in [
            "http://192.0.2.1:9",
            "http://localhost:9",
            "https://127.0.0.1:9",
            "http://user@127.0.0.1:9",
        ] {
            assert!(!with(endpoint, Reach::Loopback), "{endpoint}");
        }
        let mut missing = result;
        missing["refresh_token"] = json!("");
        assert!(parse_login(&missing, Reach::Service).is_err());
    }

    #[test]
    fn reads_homes_and_devices() {
        // `ownerId` comes as a number; the SDK turns it into text.
        let homes = json!([
            { "ownerId": 1234567, "name": "Home" },
            { "ownerId": "89", "name": "Other" },
            { "name": "No id" }
        ]);
        assert_eq!(parse_homes(&homes).unwrap(), ["1234567", "89"]);
        assert!(parse_homes(&json!({})).is_err());

        // The fields of the SDK's `CustomerDevice` that are used here.
        let devices = json!([
            { "id": "bf00000000000000000001", "name": " Lamp ", "local_key": "0123456789abcdef",
              "category": "cz", "product_id": "p", "sub": false, "online": true,
              "ip": "198.51.100.7", "status": [{ "code": "switch_1", "value": true }] },
            { "id": "bf00000000000000000002", "name": "Child", "local_key": "", "category": "wsdcg",
              "sub": true },
            { "id": "../etc", "name": "Bad id" },
            { "name": "No id" }
        ]);
        let devices = parse_devices(&devices).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Lamp");
        assert_eq!(devices[0].category, "cz");
        assert!(!devices[0].sub);
        assert!(devices[1].sub);
        let shown = format!("{devices:?}");
        assert!(
            !shown.contains("0123456789abcdef") && !shown.contains("bf0000"),
            "{shown}"
        );
        assert!(parse_devices(&json!("x")).is_err());
    }

    #[test]
    fn names_from_the_account_are_made_fit_to_show_and_lists_are_capped() {
        assert_eq!(clean_name("  Hall\tlamp \n two  "), "Hall lamp two");
        // Text that would run backwards or hide: gone.
        assert_eq!(
            clean_name("Lamp\u{202e}txt.exe\u{200b}\u{feff}\u{2066}\u{0}\u{7f}"),
            "Lamptxt.exe"
        );
        assert_eq!(clean_name("\u{200b}\u{202e}\n"), "");
        let long = clean_name(&"ñ".repeat(500));
        assert_eq!(long.chars().count(), MAX_NAME_CHARS);

        let device = |n: usize| json!({ "id": format!("bf{n:020}"), "name": "x\u{202e}y\ny", "category": "cz" });
        let many: Vec<Value> = (0..MAX_DEVICES + 44).map(device).collect();
        let devices = parse_devices(&Value::Array(many)).unwrap();
        assert_eq!(devices.len(), MAX_DEVICES);
        assert!(devices.iter().all(|device| device.name == "xy y"));
        // A category is a short code or nothing.
        let odd = json!([{ "id": "bf01", "name": "x", "category": "not a\ncategory" }]);
        assert_eq!(parse_devices(&odd).unwrap()[0].category, "");

        let homes: Vec<Value> = (0..MAX_HOMES + 4)
            .map(|n| json!({ "ownerId": n }))
            .collect();
        assert_eq!(parse_homes(&Value::Array(homes)).unwrap().len(), MAX_HOMES);
        // A home or device ID can never walk up a request's path.
        assert!(
            parse_homes(&json!([{ "ownerId": ".." }]))
                .unwrap()
                .is_empty()
        );
        assert!(parse_devices(&json!([{ "id": ".." }])).unwrap().is_empty());
    }

    #[test]
    fn keeps_only_data_points_the_device_reports_as_they_are() {
        // The fields the SDK reads in `update_device_strategy_info`.
        let relation =
            |dp: Value, code: &str, kind: &str, desc: &str, convert: &str, local: bool| {
                json!({ "dpId": dp, "statusCode": code, "valueType": kind, "valueDesc": desc,
                    "valueConvert": convert, "supportLocal": local,
                    "statusFormat": format!("{{\"{code}\":\"$\"}}"), "enumMappingMap": {} })
            };
        let result = json!({ "productKey": "fake-product", "dpStatusRelationDTOS": [
            relation(json!(1), "switch_1", "boolean", "{}", "default", true),
            relation(json!("19"), "cur_power", "Integer",
                     r#"{"unit":"W","min":0,"max":50000,"scale":1,"step":1}"#, "default", true),
            relation(json!(4), "mode", "Enum", r#"{"range":["smart","chargego"]}"#, "default", true),
            // Converted by the service's scripts: not what the device says locally.
            relation(json!(5), "status", "Enum", r#"{"range":["a"]}"#, "enum", true),
            relation(json!(6), "bright", "Integer", r#"{"min":0,"max":100}"#, "hb_range_v1", true),
            relation(json!(7), "other", "Boolean", "{}", "default", false),
            // No range: the scale would be a guess.
            relation(json!(8), "cur_voltage", "Integer", "", "default", true),
            relation(json!("x"), "bad_dp", "Boolean", "{}", "default", true)
        ] });
        let mapping = parse_data_points(&result);
        assert_eq!(mapping.keys().collect::<Vec<_>>(), ["1", "19", "4"]);
        assert_eq!(mapping["1"].code, "switch_1");
        assert!(mapping["1"].is("Boolean"));
        assert_eq!(mapping["19"].scale(), 1);
        assert_eq!(mapping["19"].unit().as_deref(), Some("W"));
        assert_eq!(mapping["4"].range(), ["smart", "chargego"]);
        assert!(parse_data_points(&json!({})).is_empty());
        assert!(parse_data_points(&Value::Null).is_empty());
    }

    #[test]
    fn a_refusal_keeps_only_its_code() {
        assert_eq!(accepted(&json!({ "success": true })), Ok(()));
        assert_eq!(
            accepted(&json!({ "success": false, "code": 12345, "msg": "free text" })),
            Err(ApiError::Refused("12345".to_owned()))
        );
        assert_eq!(
            accepted(&json!({ "success": false, "code": "has spaces and more" })),
            Err(ApiError::Refused("unknown".to_owned()))
        );
        assert_eq!(
            accepted(&json!({})),
            Err(ApiError::Refused("unknown".to_owned()))
        );
    }
}
