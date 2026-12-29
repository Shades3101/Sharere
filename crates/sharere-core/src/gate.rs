//! Who may connect at all. With "Send over the internet" on, anyone on the
//! internet can try to reach this device, so connections are checked twice:
//!
//! 1. Before the handshake ([`Gate::filter`]): a connection through a relay
//!    names its device, so one from a device that isn't paired is refused
//!    at once. Connections from internet addresses are rate-limited per
//!    address and in total, and must prove their address first.
//!    Same-network connections pass as before.
//! 2. After the handshake ([`Gate`]'s [`EndpointHooks`]): a device that
//!    isn't paired may only say hello or pair, and only over this network.
//!
//! On top of that, at most [`MAX_STRANGERS`] hellos from unpaired devices
//! run at once ([`crate::hello`] checks it).
//!
//! The one exception is an invite the user made ([`crate::invite`]): while
//! it is open, a device that isn't paired may connect from anywhere, but
//! only to present the invite's secret. A device that presented the right
//! secret may then pair from anywhere, for a few minutes.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iroh::{
    endpoint::{AfterHandshakeOutcome, Connection, EndpointHooks, Incoming, IncomingAddr, Side},
    protocol::IncomingFilterOutcome,
};
use tracing::debug;

use crate::{
    invite::Invites,
    netpath::{self, PathKind},
    proto::close,
    store::Store,
};

/// Connection attempts one internet address may make per [`WINDOW`].
pub const PER_IP: u32 = 20;
/// Connection attempts from all internet addresses together per [`WINDOW`].
pub const TOTAL: u32 = 200;
pub const WINDOW: Duration = Duration::from_secs(10);
/// Internet addresses tracked at once; when full, new ones are turned away.
const MAX_TRACKED: usize = 4096;
/// Hellos from unpaired devices handled at once.
pub const MAX_STRANGERS: usize = 16;

/// Counts connection attempts from internet addresses in fixed windows.
#[derive(Debug)]
pub struct Limiter {
    per_ip: u32,
    total: u32,
    window: Duration,
    by_ip: HashMap<IpAddr, (Instant, u32)>,
    all: (Instant, u32),
}

impl Limiter {
    pub fn new(per_ip: u32, total: u32, window: Duration) -> Self {
        Self { per_ip, total, window, by_ip: HashMap::new(), all: (Instant::now(), 0) }
    }

    /// Records an attempt from `ip`; false if it is over a limit.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if now.saturating_duration_since(self.all.0) >= self.window {
            self.all = (now, 0);
        }
        if self.all.1 >= self.total {
            return false;
        }
        if !self.by_ip.contains_key(&ip) && self.by_ip.len() >= MAX_TRACKED {
            let window = self.window;
            self.by_ip.retain(|_, (at, _)| now.saturating_duration_since(*at) < window);
            if self.by_ip.len() >= MAX_TRACKED {
                return false;
            }
        }
        let e = self.by_ip.entry(ip).or_insert((now, 0));
        if now.saturating_duration_since(e.0) >= self.window {
            *e = (now, 0);
        }
        if e.1 >= self.per_ip {
            return false;
        }
        e.1 += 1;
        self.all.1 += 1;
        true
    }
}

/// Stands for "all unpaired devices coming through relays" in the
/// [`Limiter`] (they all arrive from the relay's address).
const VIA_RELAY: IpAddr = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);

/// What to do with a connection attempt, before any handshake.
/// `may_join`: an unpaired device may connect because of an invite (one is
/// open, or this device used it).
pub fn decide(
    from: &IncomingAddr,
    validated: bool,
    is_paired: impl Fn(&iroh::EndpointId) -> bool,
    may_join: impl Fn(&iroh::EndpointId) -> bool,
    limiter: &Mutex<Limiter>,
) -> IncomingFilterOutcome {
    match from {
        // The relay vouches for who is connecting (it checked their key).
        IncomingAddr::Relay { endpoint_id, .. } => {
            if is_paired(endpoint_id) {
                IncomingFilterOutcome::Accept
            } else if may_join(endpoint_id) && limiter.lock().unwrap().allow(VIA_RELAY, Instant::now()) {
                // Checked again after the handshake: invite protocol only.
                IncomingFilterOutcome::Accept
            } else {
                IncomingFilterOutcome::Reject
            }
        }
        IncomingAddr::Ip(a) if netpath::is_local(a.ip()) => IncomingFilterOutcome::Accept,
        IncomingAddr::Ip(a) => {
            if !limiter.lock().unwrap().allow(a.ip(), Instant::now()) {
                IncomingFilterOutcome::Ignore
            } else if validated {
                IncomingFilterOutcome::Accept
            } else {
                // Prove the address is real before spending a handshake on it.
                IncomingFilterOutcome::Retry
            }
        }
        _ => IncomingFilterOutcome::Reject,
    }
}

/// Whether a device that isn't paired may use `alpn` over `path`.
/// `invite_open`: this device has an invite open. `admitted`: this device
/// presented the invite's secret.
pub fn stranger_allowed(alpn: &[u8], path: Option<PathKind>, invite_open: bool, admitted: bool) -> bool {
    let on_this_network = path == Some(PathKind::Lan);
    if alpn == crate::hello::ALPN {
        on_this_network
    } else if alpn == crate::pairing::ALPN {
        on_this_network || admitted
    } else if alpn == crate::invite::ALPN {
        invite_open
    } else {
        false
    }
}

#[derive(Clone)]
pub struct Gate {
    store: Arc<Store>,
    invites: Arc<Invites>,
    limiter: Arc<Mutex<Limiter>>,
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate")
    }
}

impl Gate {
    pub fn new(store: Arc<Store>, invites: Arc<Invites>) -> Self {
        Self { store, invites, limiter: Arc::new(Mutex::new(Limiter::new(PER_IP, TOTAL, WINDOW))) }
    }

    /// For [`iroh::protocol::RouterBuilder::incoming_filter`].
    pub fn filter(&self) -> iroh::protocol::IncomingFilter {
        let gate = self.clone();
        Arc::new(move |incoming: &Incoming| {
            let out = decide(
                &incoming.remote_addr(),
                incoming.remote_addr_validated(),
                |id| gate.store.is_paired(id),
                |id| gate.invites.is_open() || gate.invites.admitted(id),
                &gate.limiter,
            );
            if out != IncomingFilterOutcome::Accept && out != IncomingFilterOutcome::Retry {
                debug!(?out, "incoming connection refused before the handshake");
            }
            out
        })
    }
}

impl EndpointHooks for Gate {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        // Only incoming connections are judged: where we connect is our choice.
        let peer = conn.remote_id();
        if conn.side() == Side::Client
            || self.store.is_paired(&peer)
            || stranger_allowed(conn.alpn(), PathKind::of(conn), self.invites.is_open(), self.invites.admitted(&peer))
        {
            AfterHandshakeOutcome::accept()
        } else {
            debug!(path = ?PathKind::of(conn), "refused: not paired, and not on this network");
            AfterHandshakeOutcome::Reject { error_code: close::NOT_PAIRED.into(), reason: b"not paired".to_vec() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_per_address_and_in_total() {
        let mut l = Limiter::new(3, 5, Duration::from_secs(10));
        let now = Instant::now();
        let later = now + Duration::from_secs(10);
        let a: IpAddr = "203.0.113.1".parse().unwrap();
        let b: IpAddr = "203.0.113.2".parse().unwrap();
        let c: IpAddr = "203.0.113.3".parse().unwrap();
        assert!((0..3).all(|_| l.allow(a, now)));
        assert!(!l.allow(a, now), "fourth from one address in the window");
        assert!(l.allow(b, now) && l.allow(b, now));
        assert!(!l.allow(c, now), "five in total already");
        assert!(l.allow(a, later), "a new window");
        assert!(l.allow(c, later));
    }

    #[test]
    fn too_many_addresses_are_not_tracked() {
        let now = Instant::now();
        let mut l = Limiter::new(1, u32::MAX, Duration::from_secs(10));
        for i in 0..MAX_TRACKED as u32 {
            assert!(l.allow(IpAddr::from(std::net::Ipv4Addr::from(0xCB00_0000 + i)), now));
        }
        assert!(!l.allow("198.51.100.1".parse().unwrap(), now), "table full");
        assert!(l.allow("198.51.100.1".parse().unwrap(), now + Duration::from_secs(11)), "old entries expire");
    }

    #[test]
    fn strangers_via_relay_are_refused_before_the_handshake() {
        let limiter = Mutex::new(Limiter::new(PER_IP, TOTAL, WINDOW));
        let paired = iroh::SecretKey::generate().public();
        let stranger = iroh::SecretKey::generate().public();
        let url: iroh::RelayUrl = "https://relay.example.com".parse().unwrap();
        let via = |id| IncomingAddr::Relay { url: url.clone(), endpoint_id: id };
        let is_paired = |id: &iroh::EndpointId| *id == paired;
        let no_invite = |_: &iroh::EndpointId| false;
        assert_eq!(decide(&via(paired), false, is_paired, no_invite, &limiter), IncomingFilterOutcome::Accept);
        assert_eq!(decide(&via(stranger), false, is_paired, no_invite, &limiter), IncomingFilterOutcome::Reject);
        let lan = IncomingAddr::Ip("192.168.1.4:5000".parse().unwrap());
        assert_eq!(
            decide(&lan, false, is_paired, no_invite, &limiter),
            IncomingFilterOutcome::Accept,
            "LAN: as before"
        );
        let wan = IncomingAddr::Ip("203.0.113.4:5000".parse().unwrap());
        assert_eq!(
            decide(&wan, false, is_paired, no_invite, &limiter),
            IncomingFilterOutcome::Retry,
            "prove the address"
        );
        assert_eq!(decide(&wan, true, is_paired, no_invite, &limiter), IncomingFilterOutcome::Accept);
        for _ in 2..PER_IP {
            decide(&wan, true, is_paired, no_invite, &limiter);
        }
        assert_eq!(decide(&wan, true, is_paired, no_invite, &limiter), IncomingFilterOutcome::Ignore, "over the limit");
    }

    #[test]
    fn strangers_may_only_say_hello_or_pair_on_this_network() {
        use crate::{bench, hello, invite, pairing, proto};
        let plain = |alpn, path| stranger_allowed(alpn, path, false, false);
        assert!(plain(hello::ALPN, Some(PathKind::Lan)));
        assert!(plain(pairing::ALPN, Some(PathKind::Lan)));
        for path in [Some(PathKind::Direct), Some(PathKind::Relay), None] {
            assert!(!plain(pairing::ALPN, path), "{path:?}");
            assert!(!plain(hello::ALPN, path), "{path:?}");
            assert!(!plain(invite::ALPN, path), "no invite open: {path:?}");
        }
        assert!(!plain(invite::ALPN, Some(PathKind::Lan)));
        assert!(!plain(proto::ALPN, Some(PathKind::Lan)));
        assert!(!plain(bench::ALPN, Some(PathKind::Lan)));
    }

    /// An open invite lets strangers present it from anywhere, and the one
    /// that presented it pair from anywhere; nothing else changes.
    #[test]
    fn invites_open_only_what_they_need() {
        use crate::{bench, hello, invite, pairing, proto};
        for path in [Some(PathKind::Direct), Some(PathKind::Relay)] {
            assert!(stranger_allowed(invite::ALPN, path, true, false), "{path:?}");
            assert!(!stranger_allowed(pairing::ALPN, path, true, false), "not admitted yet: {path:?}");
            assert!(stranger_allowed(pairing::ALPN, path, false, true), "admitted: {path:?}");
            for alpn in [hello::ALPN, proto::ALPN, bench::ALPN] {
                assert!(!stranger_allowed(alpn, path, true, true), "{path:?}");
            }
        }

        // Through a relay: strangers get in only while an invite is open, and
        // only so many of them.
        let limiter = Mutex::new(Limiter::new(PER_IP, TOTAL, WINDOW));
        let url: iroh::RelayUrl = "https://relay.example.com".parse().unwrap();
        let stranger = IncomingAddr::Relay { url, endpoint_id: iroh::SecretKey::generate().public() };
        let unpaired = |_: &iroh::EndpointId| false;
        let invited = |_: &iroh::EndpointId| true;
        assert_eq!(decide(&stranger, false, unpaired, unpaired, &limiter), IncomingFilterOutcome::Reject);
        for _ in 0..PER_IP {
            assert_eq!(decide(&stranger, false, unpaired, invited, &limiter), IncomingFilterOutcome::Accept);
        }
        assert_eq!(
            decide(&stranger, false, unpaired, invited, &limiter),
            IncomingFilterOutcome::Reject,
            "rate-limited"
        );
    }
}
