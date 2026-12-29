//! Getting from a relay to a direct connection.
//!
//! A connection to a device on another network usually starts through a
//! relay, and iroh then tries to open a direct path (hole punching): both
//! sides send probes to each other's addresses at the same moment, which
//! opens their firewalls. The signal to start goes over the connection
//! itself, so on a relay that is already full of file data it arrives late
//! and the probes miss each other. And iroh tries again only after a
//! minute. So before sending much, [`settle`] keeps the connection quiet
//! and has iroh try a few times; [`nudge`] has it try again later.

use std::time::Duration;

use iroh::{endpoint::Connection, Endpoint, EndpointAddr, EndpointId, Watcher};
use tokio::time::Instant;

use crate::{hello, netpath::PathKind, shared::Shared};

/// How long a send waits for a direct path before using the relay.
const SETTLE_FOR: Duration = Duration::from_secs(12);
/// After waiting in vain, later sends (and reconnects) don't wait again for
/// this long: some networks never let a direct path through. The search goes
/// on in the background.
const GIVE_UP_FOR: Duration = Duration::from_secs(5 * 60);
/// Less than this is through the relay before a direct path would be found.
pub const WORTH_WAITING: u64 = 1_000_000;
/// Between tries. iroh ignores a second one within 5 seconds.
const NUDGE_EVERY: Duration = Duration::from_millis(5_500);
/// Between tries while a transfer runs through the relay.
pub const NUDGE_RUNNING: Duration = Duration::from_secs(20);
/// How long a hello waits for a direct path (the other side allows a hello
/// 5 seconds in total).
const HELLO_SETTLE: Duration = Duration::from_millis(2_500);
const LOOK: Duration = Duration::from_millis(100);

/// Whether `conn` goes through a relay and could do better.
fn could_improve(endpoint: &Endpoint, conn: &Connection) -> bool {
    PathKind::of(conn) == Some(PathKind::Relay) && !endpoint.bound_sockets().is_empty()
}

/// Has iroh try for a direct path to `peer` again: a new connection to it
/// is what makes iroh do that.
pub async fn nudge(endpoint: &Endpoint, peer: EndpointId, my_name: &str) {
    let _ = tokio::time::timeout(SETTLE_FOR, hello::query(endpoint, EndpointAddr::from(peer), my_name)).await;
}

/// Waits until `conn` is direct, for at most [`SETTLE_FOR`], trying a few
/// times. Returns at once when it isn't going through a relay, or when that
/// didn't work a moment ago.
pub async fn settle(endpoint: &Endpoint, shared: &Shared, conn: &Connection) {
    let peer = conn.remote_id();
    if !could_improve(endpoint, conn) || shared.no_direct_within(&peer, GIVE_UP_FOR) {
        return;
    }
    let start = Instant::now();
    let tries = async {
        loop {
            tokio::time::sleep(NUDGE_EVERY).await;
            nudge(endpoint, peer, &shared.device_name()).await;
        }
    };
    let direct = tokio::select! {
        d = until_direct(endpoint, conn, SETTLE_FOR) => d,
        _ = tries => false,
    };
    if conn.close_reason().is_none() {
        shared.note_direct(peer, direct);
    }
    if direct {
        tracing::info!(after_ms = start.elapsed().as_millis() as u64, "direct path found");
    } else if conn.close_reason().is_none() {
        tracing::info!("no direct path, using the relay ({})", describe(endpoint));
    }
}

/// The same for a hello, which is short and tries only once.
pub async fn settle_hello(endpoint: &Endpoint, conn: &Connection) {
    until_direct(endpoint, conn, HELLO_SETTLE).await;
}

async fn until_direct(endpoint: &Endpoint, conn: &Connection, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while could_improve(endpoint, conn) {
        if Instant::now() >= deadline || conn.close_reason().is_some() {
            return false;
        }
        tokio::time::sleep(LOOK).await;
    }
    true
}

/// What this network lets through, for logs and diagnostics. No addresses.
pub fn describe(endpoint: &Endpoint) -> String {
    let Some(r) = endpoint.net_report().get() else {
        return "this network: not checked yet".into();
    };
    let one = |works: bool, varies: Option<bool>| match (works, varies) {
        (false, _) => "no",
        (true, Some(true)) => "yes, but the address changes per destination",
        (true, _) => "yes",
    };
    format!(
        "this network: IPv4 {}; IPv6 {}",
        one(r.udp_v4, r.mapping_varies_by_dest_ipv4),
        one(r.udp_v6, r.mapping_varies_by_dest_ipv6)
    )
}
