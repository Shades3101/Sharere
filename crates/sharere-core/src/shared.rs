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
/// lost final message) is answered "already done" instead of re-sent.
const COMPLETED_TTL: Duration = Duration::from_secs(3600);

type TransferLock = Arc<tokio::sync::Mutex<()>>;
/// When a transfer finished, and where its files went.
type Completed = (Instant, Vec<PathBuf>);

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
    accepted: Mutex<HashSet<(EndpointId, TransferId)>>,
    completed: Mutex<HashMap<(EndpointId, TransferId), Completed>>,
    superseded: Mutex<HashSet<usize>>,
    reserved: AtomicU64,
    /// Pairing confirmations waiting for the user, by pair id.
    pub pending_pairs: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Held while answering an incoming pairing request.
    pub pairing_busy: tokio::sync::Mutex<()>,
    /// Consecutive pairing handshakes abandoned before the reveal, used to
    /// slow down code-guessing attempts.
    pub pairing_aborts: Mutex<u32>,
}

impl Shared {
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
            accepted: Mutex::new(HashSet::new()),
            completed: Mutex::new(HashMap::new()),
            superseded: Mutex::new(HashSet::new()),
            reserved: AtomicU64::new(0),
            pending_pairs: Mutex::new(HashMap::new()),
            pairing_busy: tokio::sync::Mutex::new(()),
            pairing_aborts: Mutex::new(0),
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

    pub fn mark_accepted(&self, peer: EndpointId, id: TransferId) {
        self.accepted.lock().unwrap().insert((peer, id));
    }
    pub fn was_accepted(&self, peer: EndpointId, id: TransferId) -> bool {
        self.accepted.lock().unwrap().contains(&(peer, id))
    }
    pub fn forget_accepted(&self, peer: EndpointId, id: TransferId) {
        self.accepted.lock().unwrap().remove(&(peer, id));
    }

    // ── running transfers ──

    /// Registers a transfer (before connecting) so it can be cancelled at
    /// any point. Returns its cancel flag.
    pub fn begin(&self, id: TransferId, peer: EndpointId) -> Arc<CancelFlag> {
        let mut t = self.transfers.lock().unwrap();
        let entry = t.entry(id).or_insert_with(|| Active { peer, conn: None, cancel: Arc::default() });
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

    pub fn mark_completed(&self, peer: EndpointId, id: TransferId, saved: Vec<PathBuf>) {
        let mut c = self.completed.lock().unwrap();
        c.retain(|_, (at, _)| at.elapsed() < COMPLETED_TTL);
        c.insert((peer, id), (Instant::now(), saved));
    }

    pub fn completed(&self, peer: EndpointId, id: TransferId) -> Option<Vec<PathBuf>> {
        self.completed
            .lock()
            .unwrap()
            .get(&(peer, id))
            .filter(|(at, _)| at.elapsed() < COMPLETED_TTL)
            .map(|(_, s)| s.clone())
    }

    // ── disk space reservations ──

    pub fn reserved(&self) -> u64 {
        self.reserved.load(Ordering::SeqCst)
    }

    /// Reserves disk space for a receive until the guard is dropped.
    pub fn reserve(self: &Arc<Self>, bytes: u64) -> Reservation {
        self.reserved.fetch_add(bytes, Ordering::SeqCst);
        Reservation { shared: self.clone(), bytes }
    }
}

pub struct Reservation {
    shared: Arc<Shared>,
    bytes: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shared.reserved.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}
