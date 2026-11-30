//! Reaching the home away from home (`docs/architecture/away-from-home.md`):
//! the home's list of relays, in the two forms it travels in, and the one
//! place the default list lives.
//!
//! - As JSON, a list of URLs: over the link (the pairing answer, and a
//!   message the home sends after every connection and on every change),
//!   and in the phone's `homes.json`.
//! - As bytes, for a payload: `count (1) ‖ for each relay: length (1) ‖
//!   host[:port]`, `https://` implied. An invitation (designed separately)
//!   can carry a home's relays this way; nothing in the link puts them in a
//!   pairing code, which stays home-network addresses only.
//!
//! Every relay is checked the same way whichever form it came in: an
//! `https` URL with a host (a name or an address), an optional port and
//! nothing else, at most [`MAX_RELAYS`] of them.

use std::fmt;

use iroh::RelayUrl;
use serde::{Deserialize, Serialize};

/// Most relays a home's list holds: n0's four, and room for the project's
/// own in front of them (the owner's decision 5 leaves that open).
pub const MAX_RELAYS: usize = 6;

/// Longest `host[:port]` of a relay: it fits the payload form's one-byte
/// length.
pub const MAX_RELAY_LEN: usize = 255;

/// Relays the project runs, tried before n0's once there are any. None
/// yet: who runs the default relay for a release is open (decision 5).
const PROJECT_RELAYS: &[&str] = &[];

/// n0's public relays, the default for development and the owner's test.
/// n0 calls them "suitable for development and testing" (see the design).
const N0_RELAYS: [&str; 4] = [
    iroh::defaults::prod::NA_EAST_RELAY_HOSTNAME,
    iroh::defaults::prod::NA_WEST_RELAY_HOSTNAME,
    iroh::defaults::prod::EU_RELAY_HOSTNAME,
    iroh::defaults::prod::AP_RELAY_HOSTNAME,
];

/// Why a relay list was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelayListError {
    #[error("not a relay address the link accepts")]
    BadRelay,
    #[error("more than {MAX_RELAYS} relays")]
    TooMany,
    #[error("the list of relays could not be read")]
    Malformed,
}

/// A home's relays, the one it is on first. Empty means none: the home
/// cannot be reached away from home (switched off, or not given any).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct RelayList(Vec<RelayUrl>);

impl fmt::Debug for RelayList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|url| url.as_str()))
            .finish()
    }
}

impl RelayList {
    /// The relays, checked; duplicates are dropped and the order kept.
    pub fn new(urls: impl IntoIterator<Item = RelayUrl>) -> Result<Self, RelayListError> {
        let mut list: Vec<RelayUrl> = Vec::new();
        for url in urls {
            relay_host(&url)?;
            if !list.contains(&url) {
                list.push(url);
            }
            if list.len() > MAX_RELAYS {
                return Err(RelayListError::TooMany);
            }
        }
        Ok(Self(list))
    }

    /// Parses and checks URLs such as `https://relay.example.org`.
    pub fn parse<'a>(urls: impl IntoIterator<Item = &'a str>) -> Result<Self, RelayListError> {
        let urls = urls
            .into_iter()
            .map(|url| {
                url.parse::<RelayUrl>()
                    .map_err(|_| RelayListError::BadRelay)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(urls)
    }

    pub fn urls(&self) -> &[RelayUrl] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The same relays with `current` (the one the home is on now) first,
    /// if it is one of them.
    pub fn with_first(&self, current: &RelayUrl) -> Self {
        let mut list = self.0.clone();
        if let Some(at) = list.iter().position(|url| url == current) {
            let url = list.remove(at);
            list.insert(0, url);
        }
        Self(list)
    }

    /// The payload form: `count ‖ (length ‖ host[:port])*`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + self.0.len() * 32);
        // At most MAX_RELAYS, each host at most MAX_RELAY_LEN: both checked
        // when the list was made.
        out.push(u8::try_from(self.0.len()).unwrap_or(u8::MAX));
        for url in &self.0 {
            let host = relay_host(url).unwrap_or_default();
            out.push(u8::try_from(host.len()).unwrap_or(u8::MAX));
            out.extend_from_slice(host.as_bytes());
        }
        out
    }

    /// Reads the payload form, strictly: the count must match, every relay
    /// must pass the same check as a URL, and nothing may be left over.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RelayListError> {
        let (&count, mut rest) = bytes.split_first().ok_or(RelayListError::Malformed)?;
        if usize::from(count) > MAX_RELAYS {
            return Err(RelayListError::TooMany);
        }
        let mut urls = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let (&len, tail) = rest.split_first().ok_or(RelayListError::Malformed)?;
            let len = usize::from(len);
            if len == 0 || tail.len() < len {
                return Err(RelayListError::Malformed);
            }
            let (host, tail) = tail.split_at(len);
            let host = std::str::from_utf8(host).map_err(|_| RelayListError::Malformed)?;
            // `host` alone: a slash, an `@` or a `?` would make it something
            // else once put in a URL.
            if !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
            {
                return Err(RelayListError::BadRelay);
            }
            let url: RelayUrl = format!("https://{host}/")
                .parse()
                .map_err(|_| RelayListError::BadRelay)?;
            if relay_host(&url)? != host {
                return Err(RelayListError::BadRelay);
            }
            urls.push(url);
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(RelayListError::Malformed);
        }
        let list = Self::new(urls)?;
        if list.len() != usize::from(count) {
            // A relay twice.
            return Err(RelayListError::Malformed);
        }
        Ok(list)
    }

    /// The relays as iroh takes them.
    #[cfg(feature = "hub")]
    pub(crate) fn relay_map(&self) -> iroh::RelayMap {
        self.0.iter().cloned().collect()
    }
}

impl TryFrom<Vec<String>> for RelayList {
    type Error = RelayListError;

    fn try_from(urls: Vec<String>) -> Result<Self, Self::Error> {
        Self::parse(urls.iter().map(String::as_str))
    }
}

impl From<RelayList> for Vec<String> {
    fn from(list: RelayList) -> Self {
        list.0.iter().map(|url| url.to_string()).collect()
    }
}

/// The default relays: the project's own first (none yet), then n0's. The
/// one place this list lives.
pub fn default_relays() -> RelayList {
    let urls = PROJECT_RELAYS
        .iter()
        .map(|url| (*url).to_owned())
        .chain(N0_RELAYS.iter().map(|host| format!("https://{host}")))
        .take(MAX_RELAYS)
        .filter_map(|url| url.parse::<RelayUrl>().ok());
    RelayList::new(urls).unwrap_or_default()
}

/// `host[:port]` of an acceptable relay URL: `https`, a host, an optional
/// port, the path `/` and nothing else.
fn relay_host(url: &RelayUrl) -> Result<String, RelayListError> {
    let acceptable = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path() == "/";
    let host = url.host_str().filter(|_| acceptable);
    let Some(host) = host else {
        return Err(RelayListError::BadRelay);
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
    {
        return Err(RelayListError::BadRelay);
    }
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    if host.len() > MAX_RELAY_LEN {
        return Err(RelayListError::BadRelay);
    }
    Ok(host)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_default_list_is_n0s_four_for_now() {
        let list = default_relays();
        assert_eq!(list.len(), 4);
        for url in list.urls() {
            assert_eq!(url.scheme(), "https");
            assert!(
                url.host_str().unwrap().ends_with(".relay.n0.iroh.link."),
                "{url}"
            );
        }
    }

    #[test]
    fn only_plain_https_relays_are_accepted() {
        for good in [
            "https://relay.example.org",
            "https://relay.example.org/",
            "https://relay.example.org:8443",
            "https://127.0.0.1:4433",
            "https://[::1]:4433",
            "https://use1-1.relay.n0.iroh.link.",
        ] {
            assert!(RelayList::parse([good]).is_ok(), "{good}");
        }
        for bad in [
            "http://relay.example.org",
            "https://user@relay.example.org",
            "https://user:pw@relay.example.org",
            "https://relay.example.org/path",
            "https://relay.example.org/?q=1",
            "https://relay.example.org/#f",
            "file:///etc/passwd",
            "relay.example.org",
            "",
        ] {
            assert_eq!(
                RelayList::parse([bad]),
                Err(RelayListError::BadRelay),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_list_holds_at_most_six_and_no_duplicates() {
        let urls: Vec<String> = (0..7).map(|n| format!("https://r{n}.example")).collect();
        let six = RelayList::parse(urls[..6].iter().map(String::as_str)).unwrap();
        assert_eq!(six.len(), 6);
        assert_eq!(
            RelayList::parse(urls.iter().map(String::as_str)),
            Err(RelayListError::TooMany)
        );
        let twice = RelayList::parse(["https://a.example", "https://a.example/"]).unwrap();
        assert_eq!(twice.len(), 1);
    }

    #[test]
    fn the_relay_the_home_is_on_comes_first() {
        let list = RelayList::parse(["https://a.example", "https://b.example"]).unwrap();
        let b: RelayUrl = "https://b.example".parse().unwrap();
        assert_eq!(list.with_first(&b).urls()[0], b);
        let elsewhere: RelayUrl = "https://c.example".parse().unwrap();
        assert_eq!(list.with_first(&elsewhere), list);
    }

    #[test]
    fn the_json_form_round_trips_and_is_checked() {
        let list = RelayList::parse(["https://a.example", "https://127.0.0.1:4433"]).unwrap();
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(json, r#"["https://a.example/","https://127.0.0.1:4433/"]"#);
        assert_eq!(serde_json::from_str::<RelayList>(&json).unwrap(), list);
        assert!(serde_json::from_str::<RelayList>(r#"["http://a.example"]"#).is_err());
        assert!(serde_json::from_str::<RelayList>(r#"["https://a.example/x"]"#).is_err());
    }

    /// The payload form: what an invitation can carry.
    #[test]
    fn the_payload_form_round_trips() {
        for list in [
            RelayList::default(),
            default_relays(),
            RelayList::parse(["https://relay.example:8443", "https://[::1]:4433"]).unwrap(),
        ] {
            let bytes = list.to_bytes();
            assert_eq!(RelayList::from_bytes(&bytes).unwrap(), list, "{list:?}");
        }
        assert_eq!(
            RelayList::parse(["https://a.example:7"])
                .unwrap()
                .to_bytes(),
            b"\x01\x0ba.example:7".to_vec()
        );
    }

    /// Decoding is strict: anything that is not exactly a list of plain
    /// relays is refused.
    #[test]
    fn the_payload_form_is_read_strictly() {
        let refused = |bytes: &[u8]| RelayList::from_bytes(bytes).is_err();
        assert!(refused(b""), "no count");
        assert!(refused(b"\x07"), "too many");
        assert!(refused(b"\x01"), "a relay missing");
        assert!(refused(b"\x01\x00"), "an empty relay");
        assert!(refused(b"\x01\x05a.ex"), "cut short");
        assert!(refused(b"\x01\x09a.example\x00"), "left over");
        assert!(refused(b"\x01\x0bu@a.example"), "a user");
        assert!(refused(b"\x01\x0ba.example/x"), "a path");
        assert!(refused(b"\x01\x0ba.example?x"), "a query");
        assert!(refused(b"\x02\x09a.example\x09a.example"), "twice");
        assert!(refused(b"\x01\x02\xff\xfe"), "not text");
        assert!(!refused(b"\x01\x09a.example"));
    }
}
