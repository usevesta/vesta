//! The measurement log for the owner's real test of away from home
//! (`docs/architecture/away-from-home-real-test.md`): every [`EVERY`], one
//! line with what the test writes down. For each connection it gives the
//! path in use and its round trip. For an endpoint with relays it gives the
//! network report's facts (UDP on IPv4 and IPv6, a global address of each
//! kind, whether the mapping varies by destination, the preferred relay).
//!
//! - **Off unless asked, and never in a release build** ([`wanted`]):
//!   `VESTA_MEASURE=1` when a debug build runs, or, for an app on a
//!   device (which has no environment of its own), when it was built.
//! - **No address is ever written**: only its kind (the home network, a
//!   direct IPv4 or IPv6 path, a relay), and a relay's host name only when
//!   it is one of n0's, which are public (any other relay is `own`: a
//!   household's own domain, or an address). The lines can be pasted into
//!   a report as they are.
//! - The phone also writes each round of attempts to reach its home
//!   ([`log_attempt`]): which way started when, and why plan B started
//!   (its head start over, the home network failed, or mobile data), which
//!   failed, and which connected after how long. That is how the head start
//!   is measured.
//! - Target `vesta::measure`, level info: `grep vesta::measure` finds them.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::Connection;
use iroh::{Endpoint, TransportAddr, Watcher};
use tokio::time::MissedTickBehavior;

use crate::payload::{in_own_prefix, is_home_network};

/// What asks for the log, when a debug build runs (or was built, for an
/// app on a device).
pub const MEASURE_ENV: &str = "VESTA_MEASURE";

/// How often a line is written.
pub const EVERY: Duration = Duration::from_secs(10);

/// This side's own IP addresses right now: a global IPv6 address in the
/// same /64 as one of them is the home network too.
pub type OwnAddrs = Arc<dyn Fn() -> Vec<IpAddr> + Send + Sync>;

/// Whether this run writes the log: a debug build (`debug`) and
/// `VESTA_MEASURE` set to `1` (`requested`). A release build never does,
/// whatever it is told.
pub fn wanted(debug: bool, requested: Option<&str>) -> bool {
    debug && requested.map(str::trim) == Some("1")
}

/// The kind of a path's address: never the address itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// An address of the home network (private, unique-local, link-local,
    /// or a global IPv6 address in this side's own /64), or this device.
    HomeNetwork,
    /// Straight to a global IPv4 address.
    DirectV4,
    /// Straight to a global IPv6 address.
    DirectV6,
    /// Through a relay.
    Relay,
    /// Anything else (a custom transport).
    Other,
}

impl PathKind {
    /// The kind of `addr`, seen from a side whose own addresses are `own`.
    pub fn of(addr: &TransportAddr, own: &[IpAddr]) -> Self {
        match addr {
            TransportAddr::Relay(_) => Self::Relay,
            TransportAddr::Ip(addr)
                if is_home_network(addr.ip()) || in_own_prefix(addr.ip(), own) =>
            {
                Self::HomeNetwork
            }
            TransportAddr::Ip(addr) => match addr.ip() {
                IpAddr::V4(_) => Self::DirectV4,
                IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                    Some(_) => Self::DirectV4,
                    None => Self::DirectV6,
                },
            },
            _ => Self::Other,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::HomeNetwork => "home-network",
            Self::DirectV4 => "direct-ipv4",
            Self::DirectV6 => "direct-ipv6",
            Self::Relay => "relay",
            Self::Other => "other",
        }
    }
}

/// The path in use on `conn`, its round trip, and how many paths it has.
pub(crate) fn selected(
    conn: &Connection,
    own: &[IpAddr],
) -> (Option<PathKind>, Option<Duration>, usize) {
    let paths = conn.paths();
    let count = paths.iter().count();
    match paths.iter().find(|path| path.is_selected()) {
        Some(path) => (
            Some(PathKind::of(path.remote_addr(), own)),
            Some(path.rtt()),
            count,
        ),
        None => (None, None, count),
    }
}

/// What the log says of a relay: its host when it is one of n0's (public
/// names), `own` for any other (a household's own domain, or an address).
pub fn relay_word(host: Option<&str>) -> &str {
    match host {
        Some(host) if host.ends_with(".iroh.link") || host.ends_with(".iroh.link.") => host,
        Some(_) => "own",
        None => "-",
    }
}

/// `yes`, `no` or `?` (not measured yet).
fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "?",
    }
}

/// One line about `endpoint`'s network report (`side`: who writes it;
/// `through`: which endpoint, as in [`log_path`]).
pub fn log_report(side: &'static str, through: &'static str, endpoint: &Endpoint) {
    match endpoint.net_report().get() {
        Some(report) => tracing::info!(
            target: "vesta::measure",
            side,
            through,
            udp_v4 = yes_no(Some(report.udp_v4)),
            udp_v6 = yes_no(Some(report.udp_v6)),
            global_v4 = yes_no(Some(report.global_v4.is_some())),
            global_v6 = yes_no(Some(report.global_v6.is_some())),
            mapping_varies_v4 = yes_no(report.mapping_varies_by_dest_ipv4),
            mapping_varies_v6 = yes_no(report.mapping_varies_by_dest_ipv6),
            relay = relay_word(report.preferred_relay.as_ref().and_then(|url| url.host_str())),
            "network report"
        ),
        None => tracing::info!(
            target: "vesta::measure",
            side,
            through,
            "network report: none yet"
        ),
    }
}

/// One line about `conn` (`side`: who writes it, `home` or `phone`;
/// `through`: the home's endpoint, `home` or `away`, or the phone's way,
/// `home-network` or `plan-b`), its own addresses being `own`.
pub fn log_path(side: &'static str, through: &'static str, conn: &Connection, own: &[IpAddr]) {
    let (kind, rtt, paths) = selected(conn, own);
    tracing::info!(
        target: "vesta::measure",
        side,
        through,
        path = kind.map_or("none", PathKind::word),
        rtt_ms = rtt.map_or(-1, |rtt| i64::try_from(rtt.as_millis()).unwrap_or(i64::MAX)),
        paths,
        "path in use"
    );
}

/// One line about an attempt to reach the home, in a round that began
/// `after` ago: `way` (`home-network` or `plan-b`), `what` happened
/// (`started`, `failed`, `looking-up` the home by name after its cached
/// addresses failed, `connected`, `none` when the round ends with no
/// connection, or `interrupted` when the phone said mobile data meanwhile), `why` (for plan B: `head-start-over`,
/// `home-network-failed`, `mobile-data`; otherwise `-`), and the kind of
/// network the phone said it was on (`local`, `mobile`, `unknown`).
pub fn log_attempt(
    way: &'static str,
    what: &'static str,
    why: &'static str,
    network: &'static str,
    after: Duration,
) {
    tracing::info!(
        target: "vesta::measure",
        side = "phone",
        way,
        what,
        why,
        network,
        after_ms = i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        "attempt"
    );
}

/// Writes a line about `conn`, and one about `report`'s network report if
/// given (only an endpoint with relays has one worth reading), every
/// [`EVERY`] until the connection ends. Ticks missed while the device slept
/// are skipped, never written in a burst.
pub async fn follow(
    side: &'static str,
    through: &'static str,
    report: Option<Endpoint>,
    own: OwnAddrs,
    conn: Connection,
) {
    let mut every = tokio::time::interval(EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = conn.closed() => {
                tracing::info!(target: "vesta::measure", side, through, "connection ended");
                return;
            }
            _ = every.tick() => {
                log_path(side, through, &conn, &own());
                if let Some(endpoint) = &report {
                    log_report(side, through, endpoint);
                }
            }
        }
    }
}

/// Writes a line about `endpoint`'s network report every [`EVERY`], for
/// as long as the task runs (the home's endpoint for away, while on).
pub async fn follow_endpoint(side: &'static str, through: &'static str, endpoint: Endpoint) {
    let mut every = tokio::time::interval(EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        every.tick().await;
        if endpoint.is_closed() {
            return;
        }
        log_report(side, through, &endpoint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a debug build that is asked writes the log.
    #[test]
    fn off_unless_asked_and_never_in_a_release_build() {
        assert!(wanted(true, Some("1")));
        assert!(wanted(true, Some(" 1 ")));
        assert!(!wanted(true, None));
        assert!(!wanted(true, Some("0")));
        assert!(!wanted(true, Some("yes")));
        assert!(!wanted(false, Some("1")));
    }

    /// The kind of an address, never the address: the home network (a
    /// global IPv6 address in this side's own /64 included), direct IPv4 or
    /// IPv6 (an IPv4-mapped one is IPv4), a relay.
    #[test]
    fn a_path_is_told_by_its_kind() {
        let own: Vec<IpAddr> = vec!["2001:db8:aa:bb::10".parse().unwrap()];
        let ip = |addr: &str| TransportAddr::Ip(addr.parse().unwrap());
        let of = |addr: &TransportAddr| PathKind::of(addr, &own);
        assert_eq!(of(&ip("192.168.1.20:4000")), PathKind::HomeNetwork);
        assert_eq!(of(&ip("[fe80::1]:4000")), PathKind::HomeNetwork);
        assert_eq!(of(&ip("[2001:db8:aa:bb::30]:4000")), PathKind::HomeNetwork);
        assert_eq!(of(&ip("203.0.113.5:4000")), PathKind::DirectV4);
        assert_eq!(of(&ip("[::ffff:203.0.113.5]:4000")), PathKind::DirectV4);
        assert_eq!(of(&ip("[2001:db8:cc::5]:4000")), PathKind::DirectV6);
        let relay = TransportAddr::Relay("https://relay.example.".parse().unwrap());
        assert_eq!(of(&relay), PathKind::Relay);
        for kind in [
            PathKind::HomeNetwork,
            PathKind::DirectV4,
            PathKind::DirectV6,
            PathKind::Relay,
            PathKind::Other,
        ] {
            assert!(!kind.word().contains('.') && !kind.word().contains(':'));
        }
    }

    /// Only n0's relays are named: a household's own relay, or one given
    /// by its address, is "own".
    #[test]
    fn only_public_relays_are_named() {
        assert_eq!(
            relay_word(Some("euc1-1.relay.n0.iroh-canary.iroh.link")),
            "euc1-1.relay.n0.iroh-canary.iroh.link"
        );
        assert_eq!(relay_word(Some("relay.example.org")), "own");
        assert_eq!(relay_word(Some("203.0.113.5")), "own");
        assert_eq!(relay_word(Some("iroh.link.example.org")), "own");
        assert_eq!(relay_word(None), "-");
    }
}
