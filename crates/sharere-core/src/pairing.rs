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
//! R → I  Nonce   { name, os, nonce_r }
//! I → R  Reveal  { nonce_i }                 (R checks the commitment)
//!        both show code(id_i, id_r, nonce_i, nonce_r) and ask the user
//! I → R  Decision{ accept }   R → I  Decision{ accept }
//! ```
//! Each side saves the other only if *both* users confirmed.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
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
    proto::hex,
    shared::Shared,
    store::{PairedDevice, Store},
    wire,
};

pub const ALPN: &[u8] = b"sharere/pair/1";
/// How long each side has to confirm the code.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Serialize, Deserialize)]
enum Msg {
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
    wire::expect_frame(recv).await
}

/// Shows the code to the local user and exchanges decisions.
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
) -> Result<PairedDevice> {
    let pair_id = hex(&rand::random::<[u8; 16]>());
    let (tx, rx) = oneshot::channel();
    shared.pending_pairs.lock().unwrap().insert(pair_id.clone(), tx);
    shared.emit(Event::PairCode { pair_id: pair_id.clone(), peer, peer_name: peer_name.clone(), code });

    // Wait for our user while also listening for the other side's
    // decision: if they decline first, our prompt is dismissed right away.
    let mut rx = rx;
    let mut theirs_fut = Box::pin(tokio::time::timeout(CONFIRM_TIMEOUT + Duration::from_secs(10), next(recv)));
    let accepted =
        |m: &Result<Result<Msg>, tokio::time::error::Elapsed>| matches!(m, Ok(Ok(Msg::Decision { accept: true })));
    let (mine, theirs) = tokio::select! {
        d = tokio::time::timeout(CONFIRM_TIMEOUT, &mut rx) => {
            let mine = matches!(d, Ok(Ok(true)));
            wire::write_frame(send, &Msg::Decision { accept: mine }).await?;
            let theirs = mine && accepted(&theirs_fut.await);
            (mine, theirs)
        }
        t = &mut theirs_fut => {
            let theirs = accepted(&t);
            let mine = theirs && matches!(tokio::time::timeout(CONFIRM_TIMEOUT, &mut rx).await, Ok(Ok(true)));
            wire::write_frame(send, &Msg::Decision { accept: mine }).await?;
            (mine, theirs)
        }
    };
    shared.pending_pairs.lock().unwrap().remove(&pair_id);
    let _ = send.finish();
    let result = if mine && theirs {
        let dev = PairedDevice { id: peer, name: peer_name, os: peer_os, paired_at: now(), last_addrs: vec![] };
        store.upsert(dev.clone())?;
        Ok(dev)
    } else if !mine {
        Err(anyhow::anyhow!("pairing was not confirmed on this device"))
    } else {
        Err(anyhow::anyhow!("pairing was not confirmed on the other device"))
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
/// confirmed, or fails.
pub async fn pair(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    store: &Store,
    addr: EndpointAddr,
) -> Result<PairedDevice> {
    let peer = addr.id;
    let conn = wire::connect(endpoint, addr, ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let nonce_i: [u8; 32] = rand::random();
    let me = &shared.config.device_name;
    wire::write_frame(
        &mut send,
        &Msg::Start { name: me.clone(), os: std::env::consts::OS.into(), commit: *blake3::hash(&nonce_i).as_bytes() },
    )
    .await?;
    let (name, os, nonce_r) = match tokio::time::timeout(CONFIRM_TIMEOUT, next(&mut recv)).await {
        Ok(Ok(Msg::Nonce { name, os, nonce })) => (clean_name(&name), clean_name(&os), nonce),
        Ok(Ok(Msg::Decision { .. })) => bail!("the other device declined pairing"),
        Ok(Ok(_)) => bail!("unexpected pairing message"),
        Ok(Err(e)) => return Err(e).context("the other device declined pairing"),
        Err(_) => bail!("the other device didn't answer"),
    };
    wire::write_frame(&mut send, &Msg::Reveal { nonce: nonce_i }).await?;
    let code = code(&endpoint.id(), &peer, &nonce_i, &nonce_r);
    let res = confirm_and_exchange(shared, store, &mut send, &mut recv, peer, name, os, code).await;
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
}

impl std::fmt::Debug for PairHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairHandler")
    }
}

impl ProtocolHandler for PairHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let res = respond(&self.shared, &self.store, self.my_id, &conn).await;
        if let Err(e) = &res {
            tracing::debug!("pairing (responder) ended: {e:#}");
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }
}

async fn respond(shared: &Arc<Shared>, store: &Store, my_id: EndpointId, conn: &Connection) -> Result<()> {
    let peer = conn.remote_id();
    // One pairing at a time keeps the UI simple and limits spam.
    let Ok(_busy) = shared.pairing_busy.try_lock() else {
        bail!("already pairing with another device");
    };
    let (mut send, mut recv) = conn.accept_bi().await?;
    let Msg::Start { name, os, commit } = tokio::time::timeout(Duration::from_secs(10), next(&mut recv)).await?? else {
        bail!("unexpected pairing message");
    };
    let (name, os) = (clean_name(&name), clean_name(&os));
    let nonce_r: [u8; 32] = rand::random();
    let me = &shared.config.device_name;
    wire::write_frame(&mut send, &Msg::Nonce { name: me.clone(), os: std::env::consts::OS.into(), nonce: nonce_r })
        .await?;
    let Msg::Reveal { nonce: nonce_i } = tokio::time::timeout(Duration::from_secs(10), next(&mut recv)).await?? else {
        bail!("unexpected pairing message");
    };
    if blake3::hash(&nonce_i).as_bytes() != &commit {
        bail!("pairing commitment mismatch");
    }
    let code = code(&peer, &my_id, &nonce_i, &nonce_r);
    confirm_and_exchange(shared, store, &mut send, &mut recv, peer, name, os, code).await?;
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
