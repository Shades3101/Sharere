//! `sharere/bench/1`: raw throughput test (the M0 go/no-go gate).
//!
//! The client opens N bidirectional streams; on each it writes a u64 byte
//! count followed by that many bytes, then finishes. The server counts what
//! it receives and replies with the count. Throughput is measured from the
//! first byte until every stream is acknowledged.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};

pub const ALPN: &[u8] = b"sharere/bench/1";
const CHUNK: usize = 1024 * 1024;
/// Server refuses absurd requests (1 TiB per stream).
const MAX_STREAM_BYTES: u64 = 1 << 40;

#[derive(Debug, Clone)]
pub struct BenchResult {
    pub bytes: u64,
    pub elapsed: Duration,
    pub streams: usize,
    pub direct: bool,
    /// The network paths the connection had at the end (for diagnosis).
    pub paths: Vec<String>,
}

impl BenchResult {
    pub fn mbit_per_s(&self) -> f64 {
        self.bytes as f64 * 8.0 / self.elapsed.as_secs_f64() / 1_000_000.0
    }
    pub fn mbyte_per_s(&self) -> f64 {
        self.bytes as f64 / self.elapsed.as_secs_f64() / 1_000_000.0
    }
}

pub async fn run(endpoint: &Endpoint, addr: EndpointAddr, total: u64, streams: usize) -> Result<BenchResult> {
    let streams = streams.max(1);
    let conn = crate::wire::connect(endpoint, addr, ALPN).await?;
    let per_stream = total / streams as u64;
    let start = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..streams {
        let conn = conn.clone();
        tasks.push(tokio::spawn(async move {
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(&per_stream.to_be_bytes()).await?;
            let buf = vec![0xA5u8; CHUNK];
            let mut left = per_stream;
            while left > 0 {
                let n = left.min(CHUNK as u64) as usize;
                send.write_all(&buf[..n]).await?;
                left -= n as u64;
            }
            send.finish()?;
            let mut ack = [0u8; 8];
            recv.read_exact(&mut ack).await?;
            let got = u64::from_be_bytes(ack);
            if got != per_stream {
                bail!("server received {got} of {per_stream} bytes");
            }
            anyhow::Ok(got)
        }));
    }
    let mut bytes = 0;
    for t in tasks {
        bytes += t.await??;
    }
    let elapsed = start.elapsed();
    let direct = conn.paths().iter().any(|p| p.is_selected() && p.is_ip());
    let paths = conn
        .paths()
        .iter()
        .map(|p| format!("{}{:?} rtt {:?}", if p.is_selected() { "* " } else { "  " }, p.remote_addr(), p.rtt()))
        .collect();
    conn.close(0u32.into(), b"done");
    Ok(BenchResult { bytes, elapsed, streams, direct, paths })
}

#[derive(Debug, Clone)]
pub struct BenchHandler;

impl ProtocolHandler for BenchHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(s) => s,
                Err(_) => return Ok(()), // client closed the connection
            };
            tokio::spawn(async move {
                let res: Result<()> = async {
                    let mut hdr = [0u8; 8];
                    recv.read_exact(&mut hdr).await?;
                    let want = u64::from_be_bytes(hdr);
                    if want > MAX_STREAM_BYTES {
                        bail!("bench request too large");
                    }
                    let mut buf = vec![0u8; CHUNK];
                    let mut got = 0u64;
                    while let Some(n) = recv.read(&mut buf).await? {
                        got += n as u64;
                    }
                    send.write_all(&got.to_be_bytes()).await?;
                    send.finish()?;
                    Ok(())
                }
                .await;
                if let Err(e) = res {
                    tracing::debug!("bench stream: {e:#}");
                }
            });
        }
    }
}
