//! Reaching the home away from home (`docs/architecture/away-from-home.md`):
//! the home's list of relays, in the two forms it travels in, and the one
//! place the default list lives.
//!
//! - As JSON, a list of URLs: over the link (the pairing answer, and a
//!   message the home sends after every connection and on every change),
//!   and in the phone's `homes.json`.
//! - As bytes, for a payload: `count (1) ‖ for each relay: length (1) ‖
//!   host[:port]`, `https://` implied. An invitation carries a home's
//!   relays this way (`docs/architecture/invitations.md`); nothing in the
//!   link puts them in a pairing code, which stays home-network addresses
//!   only.
//!
//! Every relay is checked the same way whichever form it came in: an
//! `https` URL with a host (a name or an address), an optional port and
//! nothing else, at most [`MAX_RELAYS`] of them.
//!
//! A list a phone *receives* from a home ([`RelayList::received`]) is read
//! leniently and narrowed further: what it cannot use is dropped, never an
//! error (an entry in `homes.json` or a pairing answer must not fail
//! because of it), and no relay may point inside a network (a private or
//! local address, `localhost`, a single-label or `.local` name): a fake
//! home must not make a phone send requests into whatever network it is on
//! later. A relay on the phone's own loopback is kept only from a home that
//! is itself on loopback (development and tests).
//!
//! The payload form is only ever read from a link someone sent, so reading
//! it ([`RelayList::from_bytes`]) applies the same rule, strictly: a relay
//! inside a network is an error there, loopback included. No reader of a
//! link can skip the rule, and none added later can forget it.

use std::fmt;
use std::net::IpAddr;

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
    /// A relay that points inside a network (read from a payload).
    #[error("a relay that is not on the internet")]
    Inside,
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
    /// The relays, checked; duplicates are dropped and the order kept (a
    /// name with and without its final dot is one relay).
    pub fn new(urls: impl IntoIterator<Item = RelayUrl>) -> Result<Self, RelayListError> {
        let mut list: Vec<RelayUrl> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for url in urls {
            let host = relay_host(&url)?;
            let same = same_host(&host);
            if !seen.contains(&same) {
                seen.push(same);
                list.push(url);
            }
            if list.len() > MAX_RELAYS {
                return Err(RelayListError::TooMany);
            }
        }
        Ok(Self(list))
    }

    /// A list as a phone receives it from a home: every entry this version
    /// can use and may use is kept, in order, up to [`MAX_RELAYS`];
    /// anything else is dropped, never an error. No relay inside a network
    /// (see the module's documentation); one on loopback only when
    /// `home_on_loopback`.
    pub fn received(urls: &[String], home_on_loopback: bool) -> Self {
        let mut list: Vec<RelayUrl> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for url in urls {
            let Ok(url) = url.parse::<RelayUrl>() else {
                continue;
            };
            let Ok(host) = relay_host(&url) else {
                continue;
            };
            if !reachable_from_anywhere(&url, home_on_loopback) {
                continue;
            }
            let same = same_host(&host);
            if !seen.contains(&same) && list.len() < MAX_RELAYS {
                seen.push(same);
                list.push(url);
            }
        }
        Self(list)
    }

    /// The URLs as text (what a phone receives and keeps).
    pub fn to_strings(&self) -> Vec<String> {
        self.0.iter().map(|url| url.to_string()).collect()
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
    /// must pass the same check as a URL, none may point inside a network
    /// (the rule of [`RelayList::received`], loopback included), and nothing
    /// may be left over. The list may be empty; a reader for which that
    /// means nothing (an invitation) refuses it itself.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RelayListError> {
        Self::from_bytes_on(bytes, false)
    }

    /// [`RelayList::from_bytes`], with relays on this device's loopback
    /// accepted when `loopback_ok`: iroh's relay for tests is on
    /// 127.0.0.1, and only this crate's own unit tests pass `true`
    /// (`payload::LOOPBACK_RELAYS_IN_LINKS`).
    pub(crate) fn from_bytes_on(bytes: &[u8], loopback_ok: bool) -> Result<Self, RelayListError> {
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
            if !reachable_from_anywhere(&url, loopback_ok) {
                return Err(RelayListError::Inside);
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
    #[cfg(any(feature = "hub", feature = "client"))]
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

/// What `VESTA_RELAYS` (or `vesta-hubd --relays`) names.
pub const RELAYS_ENV: &str = "VESTA_RELAYS";

/// The relays a build offers for use away from home (`away-from-home.md`,
/// section 8: no test, example or development run contacts a real relay
/// unless a developer asks). `requested` is what [`RELAYS_ENV`] says:
/// - `default`: the default list ([`default_relays`]);
/// - `none`: no relay;
/// - one or more relay URLs separated by commas: those (a household's own
///   relay, or a developer's);
/// - nothing: the default list in a release build, no relay in a debug
///   build.
pub fn default_for_build(
    release: bool,
    requested: Option<&str>,
) -> Result<Option<RelayList>, RelayListError> {
    match requested.map(str::trim) {
        Some("default") => Ok(Some(default_relays())),
        Some("none" | "") => Ok(None),
        Some(urls) => {
            RelayList::parse(urls.split(',').map(str::trim).filter(|url| !url.is_empty()))
                .map(|list| Some(list).filter(|list| !list.is_empty()))
        }
        None if release => Ok(Some(default_relays())),
        None => Ok(None),
    }
}

/// `host[:port]` compared without case or a name's final dot.
fn same_host(host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    match lower.split_once(':').filter(|_| !lower.starts_with('[')) {
        Some((name, port)) => format!("{}:{port}", name.trim_end_matches('.')),
        None if lower.starts_with('[') => lower,
        None => lower.trim_end_matches('.').to_owned(),
    }
}

/// Whether a relay a home names can only be somewhere on the internet: a
/// global address, or a name with a dot that is not `localhost` or a name
/// of a local network. A loopback address only when `loopback_ok`.
fn reachable_from_anywhere(url: &RelayUrl, loopback_ok: bool) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let literal = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = literal.parse::<IpAddr>() {
        return is_global(ip) || (loopback_ok && ip.is_loopback());
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    let local = [".localhost", ".local", ".home.arpa", ".internal", ".lan"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    name.contains('.') && name != "localhost" && !local
}

/// A unicast address that can only be on the internet: not private,
/// shared (carrier NAT), loopback, link-local, unspecified, multicast,
/// broadcast, reserved or documentation; IPv6 in `2000::/3` outside the
/// documentation range.
pub(crate) fn is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b))
                || a >= 240)
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_global(IpAddr::V4(v4)),
            None => {
                let [first, second, ..] = ip.segments();
                // NAT64's well-known prefix (an IPv6-only network reaching
                // IPv4 hosts): what counts is the IPv4 address inside.
                if ip.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                    let [.., a, b, c, d] = ip.octets();
                    return is_global(IpAddr::V4([a, b, c, d].into()));
                }
                (first & 0xe000) == 0x2000 && !(first == 0x2001 && second == 0x0db8)
            }
        },
    }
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
    /// What a phone receives from a home is read leniently and narrowed:
    /// anything unusable or pointing inside a network is dropped, never an
    /// error.
    /// NAT64's well-known prefix counts by the IPv4 address inside: an
    /// IPv6-only network with DNS64 still reaches a relay on the internet.
    #[test]
    fn nat64_addresses_count_by_the_ipv4_inside() {
        let global: IpAddr = "64:ff9b::cb00:7105".parse().unwrap(); // 203.0.113.5 inside
        let public: IpAddr = "64:ff9b::808:808".parse().unwrap(); // 8.8.8.8 inside
        let private: IpAddr = "64:ff9b::c0a8:114".parse().unwrap(); // 192.168.1.20 inside
        assert!(!is_global(global), "a documentation address inside");
        assert!(is_global(public));
        assert!(!is_global(private));
    }

    #[test]
    fn a_received_list_keeps_only_relays_on_the_internet() {
        let got = |urls: &[&str], loopback: bool| {
            let urls: Vec<String> = urls.iter().map(|u| (*u).to_owned()).collect();
            RelayList::received(&urls, loopback).to_strings()
        };
        assert_eq!(
            got(
                &[
                    "https://relay.example.org",
                    "https://8.8.4.4",
                    "https://[2a00:1450::1]:4433",
                    "https://relay.example.org.",
                ],
                false
            ),
            [
                "https://relay.example.org/",
                "https://8.8.4.4/",
                "https://[2a00:1450::1]:4433/"
            ]
        );
        for inside in [
            "https://192.168.1.1",
            "https://10.0.0.1",
            "https://172.16.0.1",
            "https://100.64.0.1",
            "https://169.254.1.1",
            "https://127.0.0.1:4433",
            "https://0.0.0.0",
            "https://[::1]",
            "https://[fd00::1]",
            "https://[fe80::1]",
            "https://[2001:db8::1]",
            "https://192.0.2.1",
            "https://localhost",
            "https://relay.localhost",
            "https://router",
            "https://nas.local",
            "https://hub.home.arpa",
            "http://relay.example.org",
            "https://relay.example.org/path",
            "not a url",
        ] {
            assert!(got(&[inside], false).is_empty(), "{inside}");
        }
        // Loopback only from a home that is itself on loopback.
        assert_eq!(
            got(&["https://127.0.0.1:4433", "https://192.168.1.1"], true),
            ["https://127.0.0.1:4433/"]
        );
        // Too many: the first six are kept, not an error.
        let many: Vec<String> = (0..9)
            .map(|n| format!("https://r{n}.example.org"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(got(&many, false).len(), MAX_RELAYS);
    }

    #[test]
    fn a_name_with_and_without_its_final_dot_is_one_relay() {
        let list = RelayList::parse(["https://a.example", "https://a.example."]).unwrap();
        assert_eq!(list.len(), 1);
        let list = RelayList::parse(["https://a.example:7", "https://A.example.:7"]).unwrap();
        assert_eq!(list.len(), 1);
        let list = RelayList::parse(["https://a.example:7", "https://a.example:8"]).unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn the_payload_form_round_trips() {
        for list in [
            RelayList::default(),
            default_relays(),
            RelayList::parse(["https://relay.example:8443", "https://[2a00:1450::1]:4433"])
                .unwrap(),
        ] {
            let bytes = list.to_bytes();
            assert_eq!(RelayList::from_bytes(&bytes).unwrap(), list, "{list:?}");
        }
        // On loopback only when the caller says so (this crate's tests).
        let local = RelayList::parse(["https://127.0.0.1:4433", "https://[::1]:4433"]).unwrap();
        assert_eq!(
            RelayList::from_bytes(&local.to_bytes()),
            Err(RelayListError::Inside)
        );
        assert_eq!(
            RelayList::from_bytes_on(&local.to_bytes(), true).unwrap(),
            local
        );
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

    /// A link can never send a phone to a relay inside a network: the rule
    /// of a list a phone receives from its home is part of reading the
    /// payload form, and there it is an error, never a relay dropped.
    #[test]
    fn the_payload_form_refuses_relays_inside_a_network() {
        let one = |host: &str| {
            let mut bytes = vec![1, u8::try_from(host.len()).unwrap()];
            bytes.extend_from_slice(host.as_bytes());
            RelayList::from_bytes(&bytes)
        };
        for inside in [
            "192.168.1.1",
            "10.0.0.1:4433",
            "172.16.0.1",
            "100.64.0.1",
            "169.254.1.1",
            "127.0.0.1:4433",
            "0.0.0.0",
            "[::1]:4433",
            "[fd00::1]",
            "[fe80::1]",
            "[2001:db8::1]",
            "[::ffff:192.168.1.1]",
            "[64:ff9b::c0a8:101]",
            "192.0.2.1",
            "localhost",
            "relay.localhost",
            "router",
            "nas.local",
            "hub.home.arpa",
            "box.internal",
            "box.lan",
        ] {
            // Refused as inside a network, or as not written the way the
            // URL would write it (`[::ffff:c0a8:101]`): refused either way.
            assert!(one(inside).is_err(), "{inside}");
        }
        assert_eq!(one("192.168.1.1"), Err(RelayListError::Inside));
        assert_eq!(one("[::ffff:c0a8:101]"), Err(RelayListError::Inside));
        assert_eq!(one("nas.local"), Err(RelayListError::Inside));
        for outside in [
            "relay.example.org",
            "relay.example.org:8443",
            "8.8.4.4",
            "[2a00:1450::1]:4433",
            "use1-1.relay.n0.iroh.link.",
        ] {
            assert!(one(outside).is_ok(), "{outside}");
        }
        // One relay inside is enough to refuse the whole list.
        let mut both = RelayList::parse(["https://relay.example.org"])
            .unwrap()
            .to_bytes();
        both[0] = 2;
        both.extend_from_slice(b"\x0b192.168.1.1");
        assert_eq!(RelayList::from_bytes(&both), Err(RelayListError::Inside));
    }

    /// A release build offers the default list; a debug build (tests, the
    /// development loop) offers nothing unless asked.
    #[test]
    fn only_a_release_build_offers_the_default_relays_unasked() {
        assert_eq!(
            default_for_build(true, None).unwrap(),
            Some(default_relays())
        );
        assert_eq!(default_for_build(false, None).unwrap(), None);
        for release in [true, false] {
            assert_eq!(
                default_for_build(release, Some("default")).unwrap(),
                Some(default_relays())
            );
            assert_eq!(default_for_build(release, Some("none")).unwrap(), None);
            assert_eq!(default_for_build(release, Some(" ")).unwrap(), None);
            let own = default_for_build(
                release,
                Some("https://relay.example, https://relay2.example:8443"),
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                own.to_strings(),
                ["https://relay.example/", "https://relay2.example:8443/"]
            );
            assert!(default_for_build(release, Some("http://relay.example")).is_err());
            assert!(default_for_build(release, Some("relay.example/path?x")).is_err());
        }
    }
}
