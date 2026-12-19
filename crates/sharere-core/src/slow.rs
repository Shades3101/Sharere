//! Working out why a transfer is slow, so the app can say so instead of
//! leaving people to guess (or to close every other app "just in case").
//!
//! During a transfer each device looks at its own side every few seconds:
//! - the network link the connection uses: Wi-Fi or cable, and the link
//!   speed the system reports;
//! - all traffic through that link, compared with the transfer's own;
//! - the round-trip time of the connection.
//!
//! When the transfer is slow it names the likeliest reason. The receiver
//! also tells the sender ([`crate::proto::Outcome::Hint`]), so the person
//! who pressed Send sees what is wrong on the other laptop.

use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use iroh::{endpoint::Connection, TransportAddr};

pub use crate::proto::SlowReason;

/// A transfer slower than this (bytes per second) counts as slow: below what
/// any working cable, or decent Wi-Fi, gives between two laptops.
pub const SLOW_RATE: f64 = 5_000_000.0;
/// …unless it is nearly done (less than this much time left at its speed).
const MIN_REMAINING: f64 = 20.0;
/// Wi-Fi link speeds below this (Mbit/s) mean a weak signal or an old
/// router: a laptop near a current router links at 300 Mbit/s or more.
const WEAK_WIFI_MBPS: u32 = 100;
/// Round-trip times above this, on a local network (normally 1–20 ms),
/// mean queues somewhere are full.
const CONGESTED_RTT: Duration = Duration::from_millis(150);
/// Other apps' traffic counts as the reason once it is at least this much
/// (bytes per second)…
const OTHER_MIN: f64 = 256_000.0;
/// …and at least this share of the transfer's own traffic.
const OTHER_SHARE: f64 = 0.5;
/// Packet headers the link counts on top of the bytes QUIC reports.
const HEADER_OVERHEAD: f64 = 1.06;
/// How often each side takes a look.
pub const EVERY: Duration = Duration::from_secs(3);
/// Diagnoses compare a sample with the one this many looks earlier (12 s).
const WINDOW: usize = 4;

/// The local network link a connection goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// The system's interface number (to notice a switch to another one).
    pub index: u32,
    pub wireless: bool,
    /// Link speed in Mbit/s, if the system reports it.
    pub mbps: Option<u32>,
    /// Bytes through the link so far, both directions (may be a 32-bit
    /// counter that wraps, as on macOS).
    pub bytes: u64,
}

/// One look at a transfer.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub at: Instant,
    /// Transfer progress in bytes.
    pub done: u64,
    /// The connection's own traffic so far, both directions.
    pub own: u64,
    pub rtt: Option<Duration>,
    pub link: Option<Link>,
}

/// The likeliest reason the transfer was slow between two looks, or `None`
/// if it wasn't slow (or nothing explains it).
pub fn diagnose(old: &Sample, new: &Sample, total: u64) -> Option<SlowReason> {
    let secs = new.at.saturating_duration_since(old.at).as_secs_f64();
    if secs < 1.0 {
        return None;
    }
    let rate = new.done.saturating_sub(old.done) as f64 / secs;
    let left = total.saturating_sub(new.done) as f64;
    if rate >= SLOW_RATE || left <= rate * MIN_REMAINING || left < 1_000_000.0 {
        return None;
    }
    if let (Some(a), Some(b)) = (old.link, new.link) {
        if a.index == b.index {
            let own = new.own.saturating_sub(old.own) as f64 / secs;
            let all = counter_delta(a.bytes, b.bytes) as f64 / secs;
            let other = (all - own * HEADER_OVERHEAD).max(0.0);
            if other >= OTHER_MIN && other >= own * OTHER_SHARE {
                return Some(SlowReason::OtherTraffic { kb_per_s: (other / 1000.0).round() as u32 });
            }
        }
        if let (true, Some(mbps)) = (b.wireless, b.mbps) {
            if mbps < WEAK_WIFI_MBPS {
                return Some(SlowReason::WeakWifi { link_mbps: mbps });
            }
        }
    }
    match new.rtt {
        Some(rtt) if rtt >= CONGESTED_RTT => {
            Some(SlowReason::Congested { delay_ms: rtt.as_millis().min(u32::MAX as u128) as u32 })
        }
        _ => None,
    }
}

/// A sentence for people: why it's slow and what helps. `device`: the other
/// device's name if the reason was measured there, `None` for this one.
pub fn explain(reason: SlowReason, device: Option<&str>) -> String {
    match (reason, device) {
        (SlowReason::OtherTraffic { kb_per_s }, None) => format!(
            "Other apps on this computer are using the network ({}). Pausing big downloads, uploads or torrents speeds this up.",
            rate(kb_per_s)
        ),
        (SlowReason::OtherTraffic { kb_per_s }, Some(d)) => format!(
            "Other apps on {d} are using the network ({}). Pausing big downloads, uploads or torrents there speeds this up.",
            rate(kb_per_s)
        ),
        (SlowReason::WeakWifi { link_mbps }, None) => format!(
            "This computer's Wi-Fi link is slow ({link_mbps} Mbit/s). Moving closer to the router, or using a network cable, speeds this up."
        ),
        (SlowReason::WeakWifi { link_mbps }, Some(d)) => format!(
            "{d}'s Wi-Fi link is slow ({link_mbps} Mbit/s). Moving it closer to the router, or using a network cable, speeds this up."
        ),
        (SlowReason::Congested { delay_ms }, _) => format!(
            "The network is slow to respond (delays of {delay_ms} ms): another device or app may be using it heavily."
        ),
    }
}

fn rate(kb_per_s: u32) -> String {
    if kb_per_s >= 1000 {
        format!("{:.1} MB/s", kb_per_s as f64 / 1000.0)
    } else {
        format!("{kb_per_s} KB/s")
    }
}

/// Growth of a byte counter that may be 32 bits wide and wrap around.
fn counter_delta(old: u64, new: u64) -> u64 {
    if new >= old {
        new - old
    } else if old <= u32::MAX as u64 {
        new + (1u64 << 32) - old
    } else {
        0 // reset (e.g. the adapter restarted)
    }
}

/// Keeps the last few looks and decides what to show, so a reason appears
/// (or goes away) only once two looks in a row agree.
#[derive(Debug)]
pub struct Watch {
    samples: VecDeque<Sample>,
    total: u64,
    shown: Option<SlowReason>,
    candidate: Option<Option<SlowReason>>,
}

impl Watch {
    pub fn new(total: u64) -> Self {
        Self { samples: VecDeque::new(), total, shown: None, candidate: None }
    }

    /// Adds a look. Returns what to show now, when that changes.
    pub fn add(&mut self, s: Sample) -> Option<Option<SlowReason>> {
        self.samples.push_back(s);
        if self.samples.len() > WINDOW + 1 {
            self.samples.pop_front();
        }
        if self.samples.len() <= WINDOW {
            return None;
        }
        let now = diagnose(&self.samples[0], &s, self.total);
        let same_kind = |a: &Option<SlowReason>, b: &Option<SlowReason>| {
            a.as_ref().map(std::mem::discriminant) == b.as_ref().map(std::mem::discriminant)
        };
        if same_kind(&now, &self.shown) {
            self.candidate = None;
            // Same reason, new figures (the link sped up, say).
            if now != self.shown {
                self.shown = now;
                return Some(now);
            }
            return None;
        }
        if self.candidate.as_ref().is_some_and(|c| same_kind(c, &now)) {
            self.candidate = None;
            self.shown = now;
            return Some(now);
        }
        self.candidate = Some(now);
        None
    }
}

/// Takes looks at one transfer's connection.
pub struct Watcher {
    conn: Connection,
    progress: Arc<AtomicU64>,
    receiving: bool,
    watch: Watch,
    /// Tests: report this instead of measuring.
    forced: Option<SlowReason>,
}

impl Watcher {
    pub fn new(
        conn: &Connection,
        progress: Arc<AtomicU64>,
        total: u64,
        receiving: bool,
        forced: Option<SlowReason>,
    ) -> Self {
        Self { conn: conn.clone(), progress, receiving, watch: Watch::new(total), forced }
    }

    /// Takes a look; returns what to show when it changes.
    pub async fn look(&mut self) -> Option<Option<SlowReason>> {
        if let Some(f) = self.forced.take() {
            return Some(Some(f));
        }
        let (remote, rtt) = selected_path(&self.conn);
        // Over the internet, long round trips are normal: they say nothing
        // about a busy network here.
        let rtt = rtt.filter(|_| remote.is_some_and(crate::netpath::is_local));
        let receiving = self.receiving;
        let link = match remote {
            // Asking the system about its interfaces can block for a moment.
            Some(ip) => tokio::time::timeout(
                Duration::from_secs(2),
                tokio::task::spawn_blocking(move || link_to(ip, receiving)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .flatten(),
            None => None,
        };
        let stats = self.conn.stats();
        self.watch.add(Sample {
            at: Instant::now(),
            done: self.progress.load(Ordering::Relaxed),
            own: stats.udp_tx.bytes + stats.udp_rx.bytes,
            rtt,
            link,
        })
    }
}

/// The address and round-trip time of the path the connection uses.
fn selected_path(conn: &Connection) -> (Option<IpAddr>, Option<Duration>) {
    conn.paths()
        .iter()
        .find(|p| p.is_selected())
        .map(|p| {
            let ip = match p.remote_addr() {
                TransportAddr::Ip(a) => Some(a.ip()),
                _ => None,
            };
            (ip, Some(p.rtt()))
        })
        .unwrap_or((None, None))
}

/// The local link used to reach `remote`, as the system reports it.
/// Blocking. `receiving`: prefer the link's receive speed (Windows reports
/// both directions; macOS only the sending one).
pub fn link_to(remote: IpAddr, receiving: bool) -> Option<Link> {
    let local = local_ip_for(remote)?;
    let iface = netdev::get_interfaces().into_iter().find(|i| match local {
        IpAddr::V4(a) => i.ipv4.iter().any(|n| n.addr() == a),
        IpAddr::V6(a) => i.ipv6.iter().any(|n| n.addr() == a),
    })?;
    let speed = if receiving {
        iface.receive_speed.or(iface.transmit_speed)
    } else {
        iface.transmit_speed.or(iface.receive_speed)
    };
    Some(Link {
        index: iface.index,
        wireless: iface.if_type == netdev::interface::types::InterfaceType::Wireless80211,
        // Bits per second; "unknown" is sometimes reported as 0 or all ones.
        mbps: speed.filter(|&s| s > 0 && s < u64::MAX / 2).map(|s| (s / 1_000_000).min(u32::MAX as u64) as u32),
        bytes: iface.stats.map(|s| s.rx_bytes.wrapping_add(s.tx_bytes)).unwrap_or(0),
    })
}

/// The local address the system would send from to reach `remote` (no
/// packet is sent: connecting a UDP socket only picks the route).
fn local_ip_for(remote: IpAddr) -> Option<IpAddr> {
    let any: IpAddr = match remote {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let s = UdpSocket::bind((any, 0)).ok()?;
    s.connect((remote, 9)).ok()?;
    Some(s.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    fn wifi(mbps: u32, bytes: u64) -> Option<Link> {
        Some(Link { index: 7, wireless: true, mbps: Some(mbps), bytes })
    }

    /// Two looks 12 s apart: `moved` bytes of the transfer, `own` bytes of
    /// its traffic, `link_bytes` through the link.
    fn pair(moved: u64, own: u64, link: (Option<Link>, Option<Link>), rtt_ms: u64) -> (Sample, Sample) {
        let t = Instant::now();
        let a = Sample { at: t, done: 100 * MB, own: 0, rtt: Some(Duration::from_millis(5)), link: link.0 };
        let b = Sample {
            at: t + Duration::from_secs(12),
            done: 100 * MB + moved,
            own,
            rtt: Some(Duration::from_millis(rtt_ms)),
            link: link.1,
        };
        (a, b)
    }

    const TOTAL: u64 = 7000 * MB;

    #[test]
    fn fast_or_nearly_done_transfers_need_no_reason() {
        let (a, b) = pair(120 * MB, 120 * MB, (wifi(30, 0), wifi(30, 130 * MB)), 400);
        assert_eq!(diagnose(&a, &b, TOTAL), None, "10 MB/s is fine");
        let (a, b) = pair(12 * MB, 12 * MB, (wifi(30, 0), wifi(30, 13 * MB)), 400);
        assert_eq!(diagnose(&a, &b, 100 * MB + 12 * MB + 5 * MB), None, "5 s left at 1 MB/s");
    }

    #[test]
    fn other_apps_traffic_is_named_first() {
        // 0.8 MB/s for us, 2.9 MB/s through the link: a torrent app running.
        let (a, b) = pair(10 * MB, 10 * MB, (wifi(54, 0), wifi(54, 35 * MB)), 400);
        let r = diagnose(&a, &b, TOTAL);
        assert!(matches!(r, Some(SlowReason::OtherTraffic { kb_per_s }) if (2000..2200).contains(&kb_per_s)), "{r:?}");
        // A little background traffic (sync, a chat app) isn't blamed.
        let (a, b) = pair(10 * MB, 10 * MB, (wifi(300, 0), wifi(300, 12 * MB)), 5);
        assert_eq!(diagnose(&a, &b, TOTAL), None);
    }

    #[test]
    fn weak_wifi_is_named_when_nothing_else_runs() {
        let (a, b) = pair(10 * MB, 10 * MB, (wifi(30, 0), wifi(30, 11 * MB)), 400);
        assert_eq!(diagnose(&a, &b, TOTAL), Some(SlowReason::WeakWifi { link_mbps: 30 }));
        // A cable is never "weak Wi-Fi", whatever its speed.
        let cable = |bytes| Some(Link { index: 3, wireless: false, mbps: Some(10), bytes });
        let (a, b) = pair(10 * MB, 10 * MB, (cable(0), cable(11 * MB)), 5);
        assert_eq!(diagnose(&a, &b, TOTAL), None);
    }

    #[test]
    fn long_delays_mean_congestion() {
        let (a, b) = pair(5 * MB, 5 * MB, (wifi(400, 0), wifi(400, 5 * MB)), 650);
        assert_eq!(diagnose(&a, &b, TOTAL), Some(SlowReason::Congested { delay_ms: 650 }));
        // Without link details (a system that doesn't report them).
        let (a, b) = pair(5 * MB, 5 * MB, (None, None), 300);
        assert_eq!(diagnose(&a, &b, TOTAL), Some(SlowReason::Congested { delay_ms: 300 }));
        let (a, b) = pair(5 * MB, 5 * MB, (None, None), 20);
        assert_eq!(diagnose(&a, &b, TOTAL), None, "slow, but nothing explains it");
    }

    #[test]
    fn a_switch_of_link_isnt_counted_as_traffic() {
        let other = Some(Link { index: 9, wireless: true, mbps: Some(400), bytes: 900 * MB });
        let (a, b) = pair(5 * MB, 5 * MB, (wifi(400, 0), other), 5);
        assert_eq!(diagnose(&a, &b, TOTAL), None);
    }

    #[test]
    fn explanations_name_the_device() {
        let other = SlowReason::OtherTraffic { kb_per_s: 1300 };
        assert!(explain(other, Some("Acer")).starts_with("Other apps on Acer are using the network (1.3 MB/s)."));
        assert!(explain(other, None).contains("on this computer"));
        let weak = SlowReason::WeakWifi { link_mbps: 30 };
        assert!(explain(weak, Some("Acer")).starts_with("Acer's Wi-Fi link is slow (30 Mbit/s)."));
        assert!(explain(SlowReason::OtherTraffic { kb_per_s: 300 }, None).contains("(300 KB/s)"));
    }

    #[test]
    fn wrapping_counters() {
        assert_eq!(counter_delta(10, 25), 15);
        assert_eq!(counter_delta(u32::MAX as u64 - 4, 5), 10);
        assert_eq!(counter_delta(1 << 40, 5), 0);
    }

    #[test]
    fn reasons_change_only_when_two_looks_agree() {
        let t = Instant::now();
        let mut w = Watch::new(TOTAL);
        let mut done = 0;
        let mut link_bytes = 0;
        // 1 MB/s on a 30 Mbit/s Wi-Fi link, looks every 3 s.
        let mut look = |w: &mut Watch, i: u64, rate: u64, mbps: u32| {
            done += rate * 3;
            link_bytes += rate * 3;
            w.add(Sample {
                at: t + Duration::from_secs(3 * i),
                done,
                own: done,
                rtt: Some(Duration::from_millis(10)),
                link: wifi(mbps, link_bytes),
            })
        };
        let shown: Vec<_> = (0..8).map(|i| look(&mut w, i, MB, 30)).collect();
        // Nothing until a full window, then the first diagnosis is a
        // candidate and the second one shows it.
        assert!(shown[..5].iter().all(Option::is_none), "{shown:?}");
        assert_eq!(shown[5], Some(Some(SlowReason::WeakWifi { link_mbps: 30 })));
        assert_eq!(shown[6], None, "unchanged");
        // New figures for the same reason are passed on at once.
        assert_eq!(look(&mut w, 8, MB, 40), Some(Some(SlowReason::WeakWifi { link_mbps: 40 })));
        // Fast again: cleared after two looks that agree.
        let next: Vec<_> = (9..16).map(|i| look(&mut w, i, 20 * MB, 400)).collect();
        assert_eq!(next.iter().flatten().collect::<Vec<_>>(), vec![&None], "{next:?}");
    }
}

#[cfg(test)]
mod system_tests {
    use super::*;

    #[test]
    fn finds_the_loopback_link() {
        let l = link_to(Ipv4Addr::LOCALHOST.into(), false).expect("loopback interface");
        assert!(!l.wireless, "{l:?}");
    }

    /// Prints the link to an address on this network, e.g.
    /// `SHARERE_LINK_TO=192.168.1.20 cargo test -p sharere-core print_link -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_link() {
        let ip: IpAddr = std::env::var("SHARERE_LINK_TO").expect("SHARERE_LINK_TO").parse().unwrap();
        for _ in 0..3 {
            let t = Instant::now();
            println!("{:?} (took {:?})", link_to(ip, false), t.elapsed());
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}
