//! `sharere/pair/1`: one-time pairing with a 6-digit comparison code.
//!
//! The iroh connection already authenticates both device keys, so the code
//! only has to prove that the device you're pairing with is the one in front
//! of you (not a look-alike on the same network). A commit/reveal of the
//! nonces stops an attacker from choosing their nonce to force a matching
//! code: the initiator commits to its nonce before seeing the responder's.
//!
//! ```text
//! I → R  Start   { name, os, commit = blake3(nonce_i) }
//! R → I  Nonce   { name, os, nonce_r }        (after a short delay, see below)
//! I → R  Reveal  { nonce_i }                 (R checks the commitment)
//!        both show code(id_i, id_r, nonce_i, nonce_r) and ask the user
//! I → R  Decision{ accept }   R → I  Decision{ accept }
//! ```
//! Each side saves the other only if *both* users confirmed.
//!
//! An initiator learns the code before revealing, so it could silently
//! abandon attempts until it gets a code it likes. The responder therefore
//! waits before every `Nonce`, and longer after each abandoned attempt,
//! which caps such guessing at a few dozen tries per pairing window.

use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Result};
use iroh::{
    endpoint::{Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr, EndpointId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::{
    events::Event,
    hello::clean_name,
    invite::Invites,
    netpath::PathKind,
    proto::{close, hex},
    shared::Shared,
    store::{PairedDevice, Store},
    wire,
};

pub const ALPN: &[u8] = b"sharere/pair/1";
/// How long each user has to confirm the code.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
/// Extra time to wait for the other side's decision after our deadline.
const DECISION_GRACE: Duration = Duration::from_secs(10);
/// Pairing messages are tiny.
const MAX_MSG: usize = 1024;
/// Time allowed for each handshake step before the code is shown.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Base delay before the responder reveals its nonce.
const NONCE_DELAY: Duration = Duration::from_secs(1);
/// Cap on the extra delay after abandoned attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long the initiator has to reveal its nonce (it does so at once).
const REVEAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Pairing messages (public only so tests can play a misbehaving peer).
#[doc(hidden)]
#[derive(Debug, Serialize, Deserialize)]
pub enum Msg {
    Start { name: String, os: String, commit: [u8; 32] },
    Nonce { name: String, os: String, nonce: [u8; 32] },
    Reveal { nonce: [u8; 32] },
    Decision { accept: bool },
}

/// The 6-digit code both screens show.
pub fn code(initiator: &EndpointId, responder: &EndpointId, nonce_i: &[u8; 32], nonce_r: &[u8; 32]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"sharere-pair-v1");
    h.update(initiator.as_bytes());
    h.update(responder.as_bytes());
    h.update(nonce_i);
    h.update(nonce_r);
    let b = h.finalize();
    let n = u32::from_le_bytes(b.as_bytes()[..4].try_into().expect("4 bytes")) % 1_000_000;
    format!("{n:06}")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

async fn next(recv: &mut RecvStream) -> Result<Msg> {
    wire::expect_frame_max(recv, MAX_MSG).await
}

async fn next_step(recv: &mut RecvStream) -> Result<Msg> {
    tokio::time::timeout(STEP_TIMEOUT, next(recv)).await.map_err(|_| anyhow!("the other device stopped responding"))?
}

/// Sends our user's answer. Time-limited: a peer that stops reading must not
/// keep the pairing going.
async fn decide(send: &mut SendStream, accept: bool) -> bool {
    let sent = tokio::time::timeout(STEP_TIMEOUT, wire::write_frame(send, &Msg::Decision { accept })).await;
    matches!(sent, Ok(Ok(())))
}

/// Shows the code to the local user and exchanges decisions. Always
/// dismisses the prompt and reports [`Event::PairFinished`], whatever
/// happens to the connection.
#[allow(clippy::too_many_arguments)]
async fn confirm_and_exchange(
    shared: &Shared,
    store: &Store,
    send: &mut SendStream,
    recv: &mut RecvStream,
    peer: EndpointId,
    peer_name: String,
    peer_os: String,
    code: String,
    remote: bool,
) -> Result<PairedDevice> {
    let _pairing = shared.pairing();
    let pair_id = hex(&rand::random::<[u8; 16]>());
    let (tx, mut rx) = oneshot::channel();
    shared.pending_pairs.lock().unwrap().insert(pair_id.clone(), tx);
    shared.emit(Event::PairCode { pair_id: pair_id.clone(), peer, peer_name: peer_name.clone(), code, remote });

    // One deadline for the whole confirmation, the same length on both
    // sides; we wait a little longer for the other side's answer than we
    // give our own user, so a late "yes" here can't pair only one side.
    let deadline = tokio::time::Instant::now() + CONFIRM_TIMEOUT;
    let mut theirs_fut = Box::pin(tokio::time::timeout_at(deadline + DECISION_GRACE, next(recv)));
    let said_yes = |m: &Result<Result<Msg>, tokio::time::error::Elapsed>| -> bool {
        matches!(m, Ok(Ok(Msg::Decision { accept: true })))
    };
    // (mine, theirs, whether the other side said "no" first)
    let (mine, theirs, they_first) = tokio::select! {
        d = tokio::time::timeout_at(deadline, &mut rx) => {
            let mine = matches!(d, Ok(Ok(true)));
            let sent = decide(send, mine).await;
            let theirs = mine && sent && said_yes(&theirs_fut.await);
            (mine, theirs, false)
        }
        t = &mut theirs_fut => {
            let theirs = said_yes(&t);
            let mine = theirs && matches!(tokio::time::timeout_at(deadline, &mut rx).await, Ok(Ok(true)));
            let sent = decide(send, mine).await;
            (mine && sent, theirs, !theirs)
        }
    };
    shared.pending_pairs.lock().unwrap().remove(&pair_id);
    // Only our own user's answer counts here; the other side's never does.
    let own = shared.pair_own.lock().unwrap().remove(&pair_id);
    let _ = send.finish();
    let result = if mine && theirs {
        let dev = PairedDevice {
            id: peer,
            name: peer_name,
            os: peer_os,
            paired_at: now(),
            last_addrs: vec![],
            // New pairings ask first unless the user said it's their own.
            auto_accept: own,
        };
        store.upsert(dev.clone()).map(|_| dev)
    } else if they_first || mine {
        Err(anyhow!("pairing was cancelled or not confirmed on the other device"))
    } else {
        Err(anyhow!("pairing was not confirmed on this device"))
    };
    shared.emit(Event::PairFinished {
        pair_id,
        peer,
        success: result.is_ok(),
        error: result.as_ref().err().map(|e| e.to_string()),
    });
    result
}

/// Starts pairing with `addr` (initiator side). Resolves when both users
/// confirmed, or fails. `remote`: with an invite, not on this network.
pub async fn pair(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    store: &Store,
    addr: EndpointAddr,
    remote: bool,
) -> Result<PairedDevice> {
    let peer = addr.id;
    let conn = wire::connect(endpoint, addr, ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let nonce_i: [u8; 32] = rand::random();
    let start = Msg::Start {
        name: shared.device_name(),
        os: std::env::consts::OS.into(),
        commit: *blake3::hash(&nonce_i).as_bytes(),
    };
    wire::write_frame(&mut send, &start).await?;
    // The responder may delay its answer (see the module docs).
    // It may also wait for its turn (another pairing in progress).
    let reply = tokio::time::timeout(MAX_BACKOFF + STEP_TIMEOUT * 2, next(&mut recv)).await;
    let (name, os, nonce_r) = match reply {
        Ok(Ok(Msg::Nonce { name, os, nonce })) => (clean_name(&name), clean_name(&os), nonce),
        Ok(Ok(Msg::Decision { .. })) | Ok(Err(_)) => {
            bail!("the other device isn't accepting pairing right now (it may be hidden or busy pairing)")
        }
        Ok(Ok(_)) => bail!("unexpected pairing message"),
        Err(_) => bail!("the other device didn't answer"),
    };
    wire::write_frame(&mut send, &Msg::Reveal { nonce: nonce_i }).await?;
    let code = code(&endpoint.id(), &peer, &nonce_i, &nonce_r);
    let res = confirm_and_exchange(shared, store, &mut send, &mut recv, peer, name, os, code, remote).await;
    // Give the final message a moment to be delivered before closing.
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    conn.close(0u32.into(), b"bye");
    res
}

#[derive(Clone)]
pub struct PairHandler {
    pub shared: Arc<Shared>,
    pub store: Arc<Store>,
    pub my_id: EndpointId,
    pub invites: Arc<Invites>,
}

impl std::fmt::Debug for PairHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairHandler")
    }
}

impl ProtocolHandler for PairHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id();
        // An invite allows one pairing attempt, whatever its outcome.
        let invited = self.invites.take(&peer);
        // The gate let several connections in on one admission: only the
        // first gets it.
        if !invited && !self.store.is_paired(&peer) && PathKind::of(&conn) != Some(PathKind::Lan) {
            conn.close(close::NOT_PAIRED.into(), b"not paired");
            return Ok(());
        }
        let res = respond(&self.shared, &self.store, self.my_id, &conn, invited).await;
        if let Err(e) = &res {
            tracing::debug!("pairing (responder) ended: {e:#}");
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }
}

async fn refuse(send: &mut SendStream) {
    let _ = wire::write_frame(send, &Msg::Decision { accept: false }).await;
    let _ = send.finish();
}

/// `invited`: the peer used this device's invite (it may be anywhere).
async fn respond(
    shared: &Arc<Shared>,
    store: &Store,
    my_id: EndpointId,
    conn: &Connection,
    invited: bool,
) -> Result<()> {
    let peer = conn.remote_id();
    // Everything before the lock is time-limited, so an idle connection
    // can't block pairing for everyone else.
    let (mut send, mut recv) = tokio::time::timeout(STEP_TIMEOUT, conn.accept_bi()).await??;
    let Msg::Start { name, os, commit } = next_step(&mut recv).await? else {
        bail!("unexpected pairing message");
    };
    // A hidden device doesn't take pairing requests, except from the device
    // its user invited.
    if !shared.config.advertise && !invited {
        refuse(&mut send).await;
        bail!("hidden: pairing request refused");
    }
    // One pairing at a time keeps the UI simple and limits code guessing.
    // Wait a little for a turn instead of refusing at once, so a stranger
    // that sends "Start" and goes silent can't lock everyone else out.
    let Ok(_busy) = tokio::time::timeout(STEP_TIMEOUT, shared.pairing_busy.lock()).await else {
        refuse(&mut send).await;
        bail!("already pairing with another device");
    };
    let (name, os) = (clean_name(&name), clean_name(&os));

    // Slow down code guessing: always a short pause, longer after attempts
    // that were abandoned before the reveal.
    let aborts = *shared.pairing_aborts.lock().unwrap();
    let delay = (NONCE_DELAY * 2u32.saturating_pow(aborts.min(5))).min(MAX_BACKOFF);
    tokio::time::sleep(delay).await;

    let nonce_r: [u8; 32] = rand::random();
    let nonce = Msg::Nonce { name: shared.device_name(), os: std::env::consts::OS.into(), nonce: nonce_r };
    wire::write_frame(&mut send, &nonce).await?;
    let started = Instant::now();
    let revealed = match tokio::time::timeout(REVEAL_TIMEOUT, next(&mut recv)).await {
        Ok(Ok(Msg::Reveal { nonce })) if blake3::hash(&nonce).as_bytes() == &commit => Some(nonce),
        _ => None,
    };
    let Some(nonce_i) = revealed else {
        let mut a = shared.pairing_aborts.lock().unwrap();
        *a = a.saturating_add(1);
        tracing::warn!(%peer, aborted_attempts = *a, "pairing attempt abandoned before the reveal");
        bail!("pairing handshake abandoned after {:?}", started.elapsed());
    };
    let code = code(&peer, &my_id, &nonce_i, &nonce_r);
    confirm_and_exchange(shared, store, &mut send, &mut recv, peer, name, os, code, invited).await?;
    // Only a completed pairing resets the slow-down: revealing and then
    // walking away must not wipe it.
    *shared.pairing_aborts.lock().unwrap() = 0;
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_six_digits_and_order_sensitive() {
        let a = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let b = iroh::SecretKey::from_bytes(&[2; 32]).public();
        let c = code(&a, &b, &[3; 32], &[4; 32]);
        assert_eq!(c.len(), 6);
        assert!(c.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(c, code(&a, &b, &[3; 32], &[4; 32]));
        assert_ne!(c, code(&b, &a, &[3; 32], &[4; 32]));
    }
}
