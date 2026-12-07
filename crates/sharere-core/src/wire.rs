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
    read_frame_max(recv, MAX_FRAME).await
}

/// Like [`read_frame`] with a caller-chosen size limit. The body is read in
/// chunks, so memory grows only as data actually arrives — announcing a
/// huge length costs a peer nothing on our side.
pub async fn read_frame_max<T: DeserializeOwned>(recv: &mut RecvStream, max: usize) -> Result<Option<T>> {
    match read_bytes_max(recv, max).await? {
        Some(buf) => Ok(Some(postcard::from_bytes(&buf).context("decoding message")?)),
        None => Ok(None),
    }
}

/// Reads one frame's raw bytes, for messages decoded by hand (e.g. to accept
/// an older layout). `Ok(None)` if the stream ended cleanly first.
pub async fn read_bytes_max(recv: &mut RecvStream, max: usize) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e).context("reading frame length"),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > max.min(MAX_FRAME) {
        bail!("peer sent an oversized message ({len} bytes)");
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    while buf.len() < len {
        let chunk = recv
            .read_chunk(len - buf.len())
            .await
            .context("reading frame body")?
            .context("peer closed the stream in the middle of a message")?;
        buf.extend_from_slice(&chunk);
    }
    Ok(Some(buf))
}

/// Reads one frame and fails if the stream ended instead.
pub async fn expect_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    read_frame(recv).await?.context("peer closed the stream unexpectedly")
}

/// [`expect_frame`] with a size limit.
pub async fn expect_frame_max<T: DeserializeOwned>(recv: &mut RecvStream, max: usize) -> Result<T> {
    read_frame_max(recv, max).await?.context("peer closed the stream unexpectedly")
}

/// Encoded size of a message, to check it fits in a frame before sending.
pub fn encoded_len<T: Serialize>(msg: &T) -> Result<usize> {
    Ok(postcard::experimental::serialized_size(msg)?)
}

/// How long to wait when connecting before giving up.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connects with a timeout, so an offline device fails quickly with a
/// helpful message instead of hanging.
pub async fn connect(endpoint: &Endpoint, addr: EndpointAddr, alpn: &[u8]) -> Result<Connection> {
    match tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, alpn)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) if no_common_protocol(&e) => Err(anyhow::Error::new(e).context(OTHER_VERSION)),
        Ok(Err(e)) => Err(anyhow::Error::new(e).context(UNREACHABLE)),
        Err(_) => bail!(UNREACHABLE),
    }
}

/// TLS alert 120 (`no_application_protocol`): the device answered but
/// speaks none of the protocols asked for, i.e. another Sharere version.
fn no_common_protocol(e: &iroh::endpoint::ConnectError) -> bool {
    use iroh::endpoint::{ConnectError, ConnectingError, ConnectionError, TransportErrorCode};
    let closed = match e {
        ConnectError::Connecting { source: ConnectingError::ConnectionError { source, .. }, .. } => source,
        ConnectError::Connection { source, .. } => source,
        _ => return false,
    };
    matches!(closed, ConnectionError::ConnectionClosed(c) if c.error_code == TransportErrorCode::crypto(120))
}

pub const OTHER_VERSION: &str =
    "the other device's Sharere is a different version that can't do this — update Sharere on both devices";

pub const UNREACHABLE: &str =
    "couldn't reach the device — make sure it's turned on, Sharere is open, and both are on the same Wi-Fi";
