//! Which way a connection goes: over this network, directly over the
//! internet, or through a relay server.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use iroh::{endpoint::Connection, TransportAddr};
use serde::{Deserialize, Serialize};

/// How a device is reached.
/// Ordered from most to least local ([`PathKind::judge`] relies on it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathKind {
    /// On the same network (a private, link-local or loopback address, or
    /// one inside a network this computer is on).
    Lan,
    /// Directly over the internet (a public address, after hole punching).
    Direct,
    /// Through a relay server: works everywhere, but slower.
    Relay,
}

impl PathKind {
    /// What the path a connection uses right now is. `None` without any
    /// open path.
    pub fn of(conn: &Connection) -> Option<PathKind> {
        Self::judge(conn.paths().iter().map(|p| (p.is_selected(), Self::of_addr(p.remote_addr()))))
    }

    /// The selected path's kind. A connection that has only just opened may
    /// not have one selected yet (common when a device has several
    /// addresses): then the least local of its open paths counts, so a
    /// same-network device isn't mistaken for a stranger from the internet,
    /// and never the other way round.
    fn judge(paths: impl Iterator<Item = (bool, PathKind)>) -> Option<PathKind> {
        let mut least_local = None;
        for (selected, kind) in paths {
            if selected {
                return Some(kind);
            }
            least_local = least_local.max(Some(kind));
        }
        least_local
    }

    pub fn of_addr(addr: &TransportAddr) -> PathKind {
        match addr {
            TransportAddr::Ip(a) => Self::of_ip(a),
            _ => PathKind::Relay,
        }
    }

    pub fn of_ip(addr: &SocketAddr) -> PathKind {
        if is_local(addr.ip()) {
            PathKind::Lan
        } else {
            PathKind::Direct
        }
    }

    /// Words for people, e.g. in the CLI.
    pub fn describe(self) -> &'static str {
        match self {
            PathKind::Lan => "same network",
            PathKind::Direct => "direct over the internet",
            PathKind::Relay => "via relay (slower)",
        }
    }
}

/// Whether `ip` is on a network this computer is on: private, link-local,
/// loopback or unique-local addresses, or any address inside one of this
/// computer's own networks (a LAN with public IPv6 addresses, say).
pub fn is_local(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    let always = match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // unique local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // link-local
        }
    };
    always || own_networks().iter().any(|n| n.contains(ip))
}

/// A network this computer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    pub fn new(addr: IpAddr, prefix: u8) -> Self {
        Self { addr, prefix }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let p = self.prefix.min(32) as u32;
                let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let p = self.prefix.min(128) as u32;
                let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

/// This computer's networks, looked up at most every few seconds.
fn own_networks() -> Vec<Net> {
    static CACHE: Mutex<Option<(Instant, Vec<Net>)>> = Mutex::new(None);
    const FRESH: Duration = Duration::from_secs(10);
    let mut c = CACHE.lock().unwrap();
    if let Some((at, nets)) = c.as_ref() {
        if at.elapsed() < FRESH {
            return nets.clone();
        }
    }
    let nets: Vec<Net> = netdev::get_interfaces()
        .into_iter()
        .flat_map(|i| {
            let v4 = i.ipv4.into_iter().map(|n| Net::new(n.addr().into(), n.prefix_len()));
            let v6 = i.ipv6.into_iter().map(|n| Net::new(n.addr().into(), n.prefix_len()));
            v4.chain(v6).collect::<Vec<_>>()
        })
        // A default route ("everything") isn't a network we're on.
        .filter(|n| n.prefix >= 8)
        .collect();
    *c = Some((Instant::now(), nets.clone()));
    nets
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a same-network device was refused pairing when no path
    /// was selected yet at the end of the handshake.
    #[test]
    fn without_a_selected_path_the_least_local_one_counts() {
        use PathKind::*;
        let judge = |p: &[(bool, PathKind)]| PathKind::judge(p.iter().copied());
        assert_eq!(judge(&[]), None);
        assert_eq!(judge(&[(false, Lan)]), Some(Lan));
        assert_eq!(judge(&[(false, Lan), (false, Direct)]), Some(Direct));
        assert_eq!(judge(&[(false, Relay), (false, Lan)]), Some(Relay));
        assert_eq!(judge(&[(false, Relay), (true, Lan)]), Some(Lan), "the selected path decides");
    }

    #[test]
    fn local_and_internet_addresses() {
        for lan in ["192.168.1.5", "10.0.0.2", "172.20.1.1", "127.0.0.1", "169.254.3.4", "fe80::1", "fd12::5", "::1"] {
            assert!(is_local(lan.parse().unwrap()), "{lan}");
        }
        // Documentation ranges: never assigned to a real interface.
        for wan in ["203.0.113.9", "198.51.100.1", "2001:db8::1", "::ffff:203.0.113.9"] {
            assert!(!is_local(wan.parse().unwrap()), "{wan}");
        }
        assert!(is_local("::ffff:192.168.1.5".parse().unwrap()), "IPv4-mapped private");
    }

    #[test]
    fn networks_contain_their_addresses() {
        let n = Net::new("2001:db8:1:2::10".parse().unwrap(), 64);
        assert!(n.contains("2001:db8:1:2::99".parse().unwrap()));
        assert!(!n.contains("2001:db8:1:3::99".parse().unwrap()));
        let n = Net::new("203.0.113.7".parse().unwrap(), 24);
        assert!(n.contains("203.0.113.200".parse().unwrap()));
        assert!(!n.contains("203.0.114.1".parse().unwrap()));
        assert!(!n.contains("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn path_kinds() {
        assert_eq!(PathKind::of_ip(&"192.168.1.9:4000".parse().unwrap()), PathKind::Lan);
        assert_eq!(PathKind::of_ip(&"203.0.113.9:4000".parse().unwrap()), PathKind::Direct);
        let relay: iroh::RelayUrl = "https://relay.example.com".parse().unwrap();
        assert_eq!(PathKind::of_addr(&TransportAddr::Relay(relay)), PathKind::Relay);
        assert_eq!(serde_json::to_string(&PathKind::Relay).unwrap(), "\"relay\"");
    }
}
