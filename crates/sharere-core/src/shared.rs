//! State shared between the [`crate::Node`] and its protocol handlers.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

use iroh::{endpoint::Connection, EndpointId};
use tokio::sync::{broadcast, oneshot, Notify};

use crate::{
    events::{Event, TransferInfo},
    node::{AcceptMode, NodeConfig},
    proto::{close, TransferId},
};

/// How long an incoming offer waits for the user before it is declined.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a finished transfer is remembered, so a retry of it (after a
/// lost final message) is answered "already done" instead of re-sent. Also
/// how long an accepted offer can be retried without asking again.
const COMPLETED_TTL: Duration = Duration::from_secs(3600);

type TransferLock = Arc<tokio::sync::Mutex<()>>;
/// When a transfer finished, a digest of what was offered, and where its
/// files went.
type Completed = (Instant, [u8; 32], Vec<PathBuf>);
/// When an offer was accepted, and a digest of exactly what it contained.
type Accepted = (Instant, [u8; 32]);

/// Disk space held for one running receive: what it still has to write.
struct Held {
    needed: u64,
    /// Progress counter of the transfer, and its value when space was held.
    progress: Arc<AtomicU64>,
    base: u64,
}

impl Held {
    fn outstanding(&self) -> u64 {
        let written = self.progress.load(Ordering::Relaxed).saturating_sub(self.base);
        self.needed.saturating_sub(written)
    }
}

/// Settings that can change while the node runs.
#[derive(Debug, Clone)]
pub struct Live {
    pub device_name: String,
    pub download_dir: PathBuf,
    pub accept_mode: AcceptMode,
}

/// Set when a transfer is cancelled; wakes anything waiting on it.
#[derive(Default)]
pub struct CancelFlag {
    set: AtomicBool,
    notify: Notify,
}

impl CancelFlag {
    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }
    fn trigger(&self) {
        self.set.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    /// Resolves once the transfer is cancelled.
    pub async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_set() {
                return;
            }
            notified.await;
        }
    }
}

struct Pending {
    token: u64,
    peer: EndpointId,
    info: TransferInfo,
    tx: oneshot::Sender<bool>,
}

struct Active {
    peer: EndpointId,
    /// This device is the sender.
    sending: bool,
    conn: Option<Connection>,
    cancel: Arc<CancelFlag>,
}

/// Result of asking the user about an incoming offer.
#[derive(Debug, PartialEq, Eq)]
pub enum Ask {
    Accept,
    Decline,
    /// A newer attempt of the same transfer replaced this prompt.
    Superseded,
    /// The sender went away while we were asking.
    Gone,
}

pub struct Shared {
    /// Values fixed for the life of the node (data dir, port, visibility…).
    pub config: NodeConfig,
    live: RwLock<Live>,
    pub events: broadcast::Sender<Event>,
    pending: Mutex<HashMap<TransferId, Pending>>,
    next_token: AtomicU64,
    transfers: Mutex<HashMap<TransferId, Active>>,
    recv_locks: Mutex<HashMap<(EndpointId, TransferId), TransferLock>>,
    accepted: Mutex<HashMap<(EndpointId, TransferId), Accepted>>,
    completed: Mutex<HashMap<(EndpointId, TransferId), Completed>>,
    superseded: Mutex<HashSet<usize>>,
    held: Mutex<HashMap<u64, Held>>,
    /// Open connections from paired devices (by stable id), so forgetting a
    /// device closes them even before a transfer is registered.
    peer_conns: Mutex<HashMap<usize, (EndpointId, Connection)>>,
    /// Pairing confirmations waiting for the user, by pair id.
    pub pending_pairs: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Pairing prompts the local user answered with "this is my own
    /// device": that device's files are then accepted without asking.
    pub pair_own: Mutex<HashSet<String>>,
    /// Held while answering an incoming pairing request.
    pub pairing_busy: tokio::sync::Mutex<()>,
    /// Consecutive pairing handshakes abandoned before the reveal, used to
    /// slow down code-guessing attempts.
    pub pairing_aborts: Mutex<u32>,
    /// Hellos from unpaired devices running now (see `gate::MAX_STRANGERS`).
    pub strangers: Arc<tokio::sync::Semaphore>,
    /// Held (by [`Shared::pairing`]) from showing a pairing code until both
    /// sides answered.
    pairings: Arc<()>,
    /// How far files of interrupted transfers were checked (see `hashmemo`).
    pub memo: crate::hashmemo::HashMemo,
    /// Paired devices that said hello to us, and the address they came
    /// from: greeted back, so a device we couldn't find ourselves (on a
    /// laptop's hotspot, mDNS can miss it) still shows up.
    pub knocks: Mutex<HashMap<EndpointId, std::net::SocketAddr>>,
    pub knocked: Notify,
    /// How running transfers reach devices, for the device list.
    pub routes: Mutex<HashMap<EndpointId, crate::netpath::PathKind>>,
    pub routes_changed: Notify,
    /// Devices a send recently found no direct path to, and when.
    no_direct: Mutex<HashMap<EndpointId, std::time::Instant>>,
}

impl Shared {
    /// Marks a pairing as going on while the returned value is kept.
    pub fn pairing(&self) -> Arc<()> {
        self.pairings.clone()
    }

    pub fn is_pairing(&self) -> bool {
        Arc::strong_count(&self.pairings) > 1
    }

    pub fn new(config: NodeConfig) -> Arc<Self> {
        let (events, _) = broadcast::channel(4096);
        let live = Live {
            device_name: config.device_name.clone(),
            download_dir: config.download_dir.clone(),
            accept_mode: config.accept_mode,
        };
        Arc::new(Self {
            config,
            live: RwLock::new(live),
            events,
            pending: Mutex::new(HashMap::new()),
            next_token: AtomicU64::new(1),
            transfers: Mutex::new(HashMap::new()),
            recv_locks: Mutex::new(HashMap::new()),
            accepted: Mutex::new(HashMap::new()),
            completed: Mutex::new(HashMap::new()),
            superseded: Mutex::new(HashSet::new()),
            held: Mutex::new(HashMap::new()),
            peer_conns: Mutex::new(HashMap::new()),
            pending_pairs: Mutex::new(HashMap::new()),
            pair_own: Mutex::new(HashSet::new()),
            pairing_busy: tokio::sync::Mutex::new(()),
            pairing_aborts: Mutex::new(0),
            strangers: Arc::new(tokio::sync::Semaphore::new(crate::gate::MAX_STRANGERS)),
            pairings: Arc::new(()),
            memo: Default::default(),
            knocks: Mutex::new(HashMap::new()),
            knocked: Notify::new(),
            routes: Default::default(),
            routes_changed: Notify::new(),
            no_direct: Default::default(),
        })
    }

    // ── live settings ──

    pub fn device_name(&self) -> String {
        self.live.read().unwrap().device_name.clone()
    }
    pub fn download_dir(&self) -> PathBuf {
        self.live.read().unwrap().download_dir.clone()
    }
    pub fn accept_mode(&self) -> AcceptMode {
        self.live.read().unwrap().accept_mode
    }
    pub fn set_live(&self, live: Live) {
        *self.live.write().unwrap() = live;
    }

    pub fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    // ── incoming offers ──

    /// Asks the user about an offer (emits [`Event::Incoming`]). Gives up if
    /// the sender disconnects, or a newer attempt of the same transfer
    /// replaces this one.
    pub async fn ask(&self, id: TransferId, peer: EndpointId, info: TransferInfo, conn: &Connection) -> Ask {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        // Replacing an older prompt drops its sender, which wakes it up.
        self.pending.lock().unwrap().insert(id, Pending { token, peer, info: info.clone(), tx });
        self.emit(Event::Incoming { transfer: info });
        let result = tokio::select! {
            r = tokio::time::timeout(ASK_TIMEOUT, rx) => match r {
                Ok(Ok(true)) => Ask::Accept,
                Ok(Err(_)) => Ask::Superseded,
                _ => Ask::Decline,
            },
            _ = conn.closed() => Ask::Gone,
        };
        let mut pending = self.pending.lock().unwrap();
        if pending.get(&id).is_some_and(|p| p.token == token) {
            pending.remove(&id);
        } else if result == Ask::Gone {
            // A newer prompt for this transfer is showing; leave it be.
            return Ask::Superseded;
        }
        result
    }

    /// Answers a pending incoming offer. Returns false if nothing was pending.
    pub fn respond(&self, id: &TransferId, accept: bool) -> bool {
        match self.pending.lock().unwrap().remove(id) {
            Some(p) => p.tx.send(accept).is_ok(),
            None => false,
        }
    }

    /// Offers currently waiting for the user (for a UI that just opened).
    pub fn pending_offers(&self) -> Vec<TransferInfo> {
        self.pending.lock().unwrap().values().map(|p| p.info.clone()).collect()
    }

    /// Remembers that the user accepted this exact offer (`digest`), so an
    /// automatic retry of it doesn't ask again.
    /// Call it again when an accepted attempt fails: the hour counts from
    /// the end of the last attempt.
    pub fn mark_accepted(&self, peer: EndpointId, id: TransferId, digest: [u8; 32]) {
        let running: HashSet<(EndpointId, TransferId)> =
            self.transfers.lock().unwrap().iter().map(|(id, a)| (a.peer, *id)).collect();
        let mut a = self.accepted.lock().unwrap();
        a.retain(|k, (at, _)| at.elapsed() < COMPLETED_TTL || running.contains(k));
        a.insert((peer, id), (Instant::now(), digest));
    }
    /// True if this exact offer was accepted recently, or its transfer is
    /// still running (however long it has taken). A different offer under
    /// the same id must be asked about again.
    pub fn was_accepted(&self, peer: EndpointId, id: TransferId, digest: [u8; 32]) -> bool {
        let running = self.transfers.lock().unwrap().get(&id).is_some_and(|a| a.peer == peer);
        self.accepted
            .lock()
            .unwrap()
            .get(&(peer, id))
            .is_some_and(|(at, d)| *d == digest && (running || at.elapsed() < COMPLETED_TTL))
    }
    pub fn forget_accepted(&self, peer: EndpointId, id: TransferId) {
        self.accepted.lock().unwrap().remove(&(peer, id));
    }

    // ── running transfers ──

    /// Registers a transfer (before connecting) so it can be cancelled at
    /// any point. Returns its cancel flag.
    pub fn begin(&self, id: TransferId, peer: EndpointId, sending: bool) -> Arc<CancelFlag> {
        let mut t = self.transfers.lock().unwrap();
        let entry = t.entry(id).or_insert_with(|| Active { peer, sending, conn: None, cancel: Arc::default() });
        entry.peer = peer;
        entry.cancel.clone()
    }

    /// Attaches the current connection. If the transfer was cancelled in the
    /// meantime, the connection is closed right away.
    pub fn set_conn(&self, id: TransferId, conn: &Connection) {
        let mut t = self.transfers.lock().unwrap();
        if let Some(a) = t.get_mut(&id) {
            if a.cancel.is_set() {
                conn.close(close::CANCELLED.into(), b"cancelled");
            }
            a.conn = Some(conn.clone());
        }
    }

    pub fn end(&self, id: &TransferId) {
        self.transfers.lock().unwrap().remove(id);
    }

    /// Transfers running now (either direction, including ones reconnecting).
    /// Notes whether a direct path to `peer` was found.
    pub fn note_direct(&self, peer: EndpointId, found: bool) {
        let mut m = self.no_direct.lock().unwrap();
        if found {
            m.remove(&peer);
        } else {
            m.insert(peer, std::time::Instant::now());
        }
    }

    /// Whether looking for a direct path to `peer` failed within `ago`.
    pub fn no_direct_within(&self, peer: &EndpointId, ago: std::time::Duration) -> bool {
        self.no_direct.lock().unwrap().get(peer).is_some_and(|t| t.elapsed() < ago)
    }

    /// Whether a transfer with `peer` is running, either way.
    pub fn in_transfer_with(&self, peer: &EndpointId) -> bool {
        self.transfers.lock().unwrap().values().any(|t| t.peer == *peer)
    }

    pub fn running(&self) -> usize {
        self.transfers.lock().unwrap().len()
    }

    /// Cancels a running transfer (either direction) or declines a pending one.
    pub fn cancel(&self, id: &TransferId) -> bool {
        if self.respond(id, false) {
            return true;
        }
        let t = self.transfers.lock().unwrap();
        match t.get(id) {
            Some(a) => {
                a.cancel.trigger();
                if let Some(c) = &a.conn {
                    c.close(close::CANCELLED.into(), b"cancelled");
                }
                true
            }
            None => false,
        }
    }

    pub fn was_cancelled(&self, id: &TransferId) -> bool {
        self.transfers.lock().unwrap().get(id).is_some_and(|a| a.cancel.is_set())
    }

    /// Stops everything involving `peer` (used when a device is forgotten).
    pub fn drop_peer(&self, peer: &EndpointId) {
        self.accepted.lock().unwrap().retain(|(p, _), _| p != peer);
        let ids: Vec<TransferId> =
            self.pending.lock().unwrap().iter().filter(|(_, p)| p.peer == *peer).map(|(id, _)| *id).collect();
        for id in ids {
            self.respond(&id, false);
        }
        for a in self.transfers.lock().unwrap().values().filter(|a| a.peer == *peer) {
            a.cancel.trigger();
            if let Some(c) = &a.conn {
                c.close(close::NOT_PAIRED.into(), b"not paired");
            }
        }
        for (p, c) in self.peer_conns.lock().unwrap().values() {
            if p == peer {
                c.close(close::NOT_PAIRED.into(), b"not paired");
            }
        }
    }

    /// Stops the waiting of every outgoing send (the node is shutting down,
    /// so they can't succeed). Their connections are not closed here, so
    /// the receivers keep what they have for a resume.
    pub fn stop_sends(&self) {
        for a in self.transfers.lock().unwrap().values().filter(|a| a.sending) {
            a.cancel.trigger();
        }
    }

    /// Tracks a connection from a paired device until the guard is dropped.
    /// Call it *before* checking that the device is paired: then a device
    /// forgotten in between is either refused or has its connection closed.
    pub fn track(self: &Arc<Self>, conn: &Connection) -> Tracked {
        let key = conn.stable_id();
        self.peer_conns.lock().unwrap().insert(key, (conn.remote_id(), conn.clone()));
        Tracked { shared: self.clone(), key }
    }

    /// Names of the partial-data folders of transfers running right now
    /// (`<peer>-<transfer id>`), which the stale-data sweep must leave alone.
    pub fn active_partials(&self) -> HashSet<String> {
        self.transfers
            .lock()
            .unwrap()
            .iter()
            .map(|(id, a)| format!("{}-{}", &a.peer.to_string()[..16], crate::proto::hex(id)))
            .collect()
    }

    /// Per-(peer, transfer) lock for the receive side. If an older
    /// connection from the same peer is still running this transfer (the
    /// sender retried), it is closed so the new attempt can take over.
    pub fn transfer_lock(&self, peer: EndpointId, id: TransferId, new: &Connection) -> TransferLock {
        if let Some(a) = self.transfers.lock().unwrap().get(&id) {
            if let Some(old) = &a.conn {
                if old.remote_id() == peer && old.stable_id() != new.stable_id() {
                    self.superseded.lock().unwrap().insert(old.stable_id());
                    old.close(close::ERROR.into(), b"superseded");
                }
            }
        }
        let mut locks = self.recv_locks.lock().unwrap();
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry((peer, id)).or_default().clone()
    }

    /// True (once) if this connection was replaced by a newer attempt.
    pub fn take_superseded(&self, conn: &Connection) -> bool {
        self.superseded.lock().unwrap().remove(&conn.stable_id())
    }

    // ── completed transfers ──

    pub fn mark_completed(&self, peer: EndpointId, id: TransferId, digest: [u8; 32], saved: Vec<PathBuf>) {
        let mut c = self.completed.lock().unwrap();
        c.retain(|_, (at, _, _)| at.elapsed() < COMPLETED_TTL);
        c.insert((peer, id), (Instant::now(), digest, saved));
    }

    /// Where a recent transfer of exactly this offer went, if it finished.
    /// A changed offer under the same id is a new transfer.
    pub fn completed(&self, peer: EndpointId, id: TransferId, digest: [u8; 32]) -> Option<Vec<PathBuf>> {
        self.completed
            .lock()
            .unwrap()
            .get(&(peer, id))
            .filter(|(at, d, _)| *d == digest && at.elapsed() < COMPLETED_TTL)
            .map(|(_, _, s)| s.clone())
    }

    // ── disk space reservations ──

    /// Disk space still to be written by running receives. Bytes already
    /// written are no longer counted: they are gone from the free space.
    pub fn reserved(&self) -> u64 {
        self.held.lock().unwrap().values().map(Held::outstanding).sum()
    }

    /// Holds `needed` bytes of disk space for a receive until the guard is
    /// dropped, shrinking as `progress` grows past its current value.
    pub fn reserve(self: &Arc<Self>, needed: u64, progress: Arc<AtomicU64>) -> Reservation {
        let key = self.next_token.fetch_add(1, Ordering::Relaxed);
        let base = progress.load(Ordering::Relaxed);
        self.held.lock().unwrap().insert(key, Held { needed, progress, base });
        Reservation { shared: self.clone(), key }
    }
}

pub struct Reservation {
    shared: Arc<Shared>,
    key: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shared.held.lock().unwrap().remove(&self.key);
    }
}

pub struct Tracked {
    shared: Arc<Shared>,
    key: usize,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.shared.peer_conns.lock().unwrap().remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (review 2): bytes already written were counted twice
    /// (gone from free space *and* still reserved), so a second transfer
    /// was declined for lack of space that was really there.
    #[test]
    fn reservation_shrinks_as_data_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(NodeConfig::new(dir.path().to_path_buf()));
        let progress = Arc::new(AtomicU64::new(1_000)); // resumed: 1000 bytes were already there
        let r = shared.reserve(10_000, progress.clone());
        assert_eq!(shared.reserved(), 10_000);
        progress.fetch_add(4_000, Ordering::Relaxed);
        assert_eq!(shared.reserved(), 6_000);
        progress.fetch_add(60_000, Ordering::Relaxed);
        assert_eq!(shared.reserved(), 0);
        drop(r);
        assert_eq!(shared.reserved(), 0);
    }

    /// Regression (review 2): "already accepted" was keyed by id only, so a
    /// different offer reusing the id skipped the "Ask" prompt.
    #[test]
    fn acceptance_is_for_one_exact_offer() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(NodeConfig::new(dir.path().to_path_buf()));
        let peer = iroh::SecretKey::from_bytes(&[1; 32]).public();
        shared.mark_accepted(peer, [7; 16], [1; 32]);
        assert!(shared.was_accepted(peer, [7; 16], [1; 32]));
        assert!(!shared.was_accepted(peer, [7; 16], [2; 32]));
        shared.drop_peer(&peer);
        assert!(!shared.was_accepted(peer, [7; 16], [1; 32]), "forgetting a device clears it");
    }

    /// Regression (review 3): consent expired an hour after a long transfer
    /// *started*, so a retry after a drop was asked about again.
    #[test]
    fn running_transfer_stays_accepted_past_the_hour() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(NodeConfig::new(dir.path().to_path_buf()));
        let peer = iroh::SecretKey::from_bytes(&[1; 32]).public();
        // (A machine up for less than two hours can't go back that far.)
        let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(7200)) else { return };
        shared.accepted.lock().unwrap().insert((peer, [8; 16]), (long_ago, [1; 32]));
        assert!(!shared.was_accepted(peer, [8; 16], [1; 32]), "expired when nothing runs");
        let _flag = shared.begin([8; 16], peer, false);
        assert!(shared.was_accepted(peer, [8; 16], [1; 32]), "still running: still accepted");
        shared.mark_accepted(peer, [9; 16], [2; 32]); // pruning must spare it too
        assert!(shared.was_accepted(peer, [8; 16], [1; 32]));
        shared.end(&[8; 16]);
        shared.mark_accepted(peer, [8; 16], [1; 32]); // what a failed attempt does
        assert!(shared.was_accepted(peer, [8; 16], [1; 32]), "an hour from the end of the attempt");
    }

    /// Review 3: shutting down stops outgoing sends that are still waiting
    /// (they hold the node, and with it the network port), but never marks
    /// a receive as cancelled — that would delete its partial data.
    #[test]
    fn stopping_sends_leaves_receives_alone() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(NodeConfig::new(dir.path().to_path_buf()));
        let peer = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let send = shared.begin([1; 16], peer, true);
        let recv = shared.begin([2; 16], peer, false);
        shared.stop_sends();
        assert!(send.is_set());
        assert!(!recv.is_set());
    }
}
