//! State shared between the [`crate::Node`] and its protocol handlers.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use iroh::{endpoint::Connection, EndpointId};
use tokio::sync::{broadcast, oneshot};

use crate::{
    events::{Event, TransferInfo},
    node::NodeConfig,
    proto::{close, TransferId},
};

/// How long an incoming offer waits for the user before it is declined.
type TransferLock = Arc<tokio::sync::Mutex<()>>;

pub const ASK_TIMEOUT: Duration = Duration::from_secs(120);

pub struct Shared {
    pub config: NodeConfig,
    pub events: broadcast::Sender<Event>,
    pending: Mutex<HashMap<TransferId, oneshot::Sender<bool>>>,
    active: Mutex<HashMap<TransferId, Connection>>,
    cancelled: Mutex<HashSet<TransferId>>,
    recv_locks: Mutex<HashMap<(EndpointId, TransferId), TransferLock>>,
    /// Pairing confirmations waiting for the user, by pair id.
    pub pending_pairs: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Held while answering an incoming pairing request.
    pub pairing_busy: tokio::sync::Mutex<()>,
}

impl Shared {
    pub fn new(config: NodeConfig) -> Arc<Self> {
        let (events, _) = broadcast::channel(4096);
        Arc::new(Self {
            config,
            events,
            pending: Mutex::new(HashMap::new()),
            active: Mutex::new(HashMap::new()),
            cancelled: Mutex::new(HashSet::new()),
            recv_locks: Mutex::new(HashMap::new()),
            pending_pairs: Mutex::new(HashMap::new()),
            pairing_busy: tokio::sync::Mutex::new(()),
        })
    }

    pub fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    /// Emits `Incoming` and waits for the user's decision (or timeout).
    pub async fn ask(&self, id: TransferId, info: TransferInfo) -> bool {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.emit(Event::Incoming { transfer: info });
        let decision = tokio::time::timeout(ASK_TIMEOUT, rx).await;
        self.pending.lock().unwrap().remove(&id);
        matches!(decision, Ok(Ok(true)))
    }

    /// Answers a pending incoming offer. Returns false if nothing was pending.
    pub fn respond(&self, id: &TransferId, accept: bool) -> bool {
        match self.pending.lock().unwrap().remove(id) {
            Some(tx) => tx.send(accept).is_ok(),
            None => false,
        }
    }

    pub fn register(&self, id: TransferId, conn: Connection) {
        self.active.lock().unwrap().insert(id, conn);
    }

    pub fn unregister(&self, id: &TransferId) {
        self.active.lock().unwrap().remove(id);
        self.cancelled.lock().unwrap().remove(id);
    }

    /// Cancels an active transfer (either direction) or declines a pending one.
    pub fn cancel(&self, id: &TransferId) -> bool {
        if self.respond(id, false) {
            return true;
        }
        let conn = self.active.lock().unwrap().get(id).cloned();
        match conn {
            Some(conn) => {
                self.cancelled.lock().unwrap().insert(*id);
                conn.close(close::CANCELLED.into(), b"cancelled");
                true
            }
            None => false,
        }
    }

    /// Per-(peer, transfer) lock for the receive side. If an older
    /// connection from the same peer is still running this transfer (the
    /// sender retried), it is closed so the new attempt can take over.
    pub fn transfer_lock(&self, peer: EndpointId, id: TransferId, new: &Connection) -> TransferLock {
        if let Some(old) = self.active.lock().unwrap().get(&id) {
            if old.remote_id() == peer && old.stable_id() != new.stable_id() {
                old.close(close::ERROR.into(), b"superseded");
            }
        }
        let mut locks = self.recv_locks.lock().unwrap();
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry((peer, id)).or_default().clone()
    }

    pub fn was_cancelled(&self, id: &TransferId) -> bool {
        self.cancelled.lock().unwrap().contains(id)
    }
}
