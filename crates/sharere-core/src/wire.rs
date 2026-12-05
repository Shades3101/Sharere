//! Length-prefixed postcard framing for control messages on QUIC streams.
//!
//! Every control message is `u32 big-endian length` + `postcard bytes`.
//! Lengths above [`MAX_FRAME`] are rejected before allocating, so a hostile
//! peer cannot make us allocate unbounded memory.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use iroh::{
    endpoint::{Connection, RecvStream, SendStream},
    Endpoint, EndpointAddr,
};
use serde::{de::DeserializeOwned, Serialize};

/// Upper bound for a single control frame (an Offer for ~100k files fits).
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

pub async fn write_frame<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let bytes = postcard::to_allocvec(msg).context("encoding message")?;
    if bytes.len() > MAX_FRAME {
        bail!("message too large ({} bytes)", bytes.len());
    }
    send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

/// Reads one frame. Returns `Ok(None)` if the stream ended cleanly before a
/// new frame started.
pub async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<Option<T>> {
    let mut len = [0u8; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e).context("reading frame length"),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("peer sent an oversized frame ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await.context("reading frame body")?;
    let msg = postcard::from_bytes(&buf).context("decoding message")?;
    Ok(Some(msg))
}

/// Reads one frame and fails if the stream ended instead.
pub async fn expect_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    read_frame(recv).await?.context("peer closed the stream unexpectedly")
}

/// How long to wait when connecting before giving up.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connects with a timeout, so an offline device fails quickly with a
/// helpful message instead of hanging.
pub async fn connect(endpoint: &Endpoint, addr: EndpointAddr, alpn: &[u8]) -> Result<Connection> {
    match tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, alpn)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(anyhow::Error::new(e).context(UNREACHABLE)),
        Err(_) => bail!(UNREACHABLE),
    }
}

pub const UNREACHABLE: &str =
    "couldn't reach the device — make sure it's turned on, Sharere is open, and both are on the same Wi-Fi";
