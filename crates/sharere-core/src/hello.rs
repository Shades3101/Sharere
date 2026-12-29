//! `sharere/hello/1`: tiny handshake to learn a device's name before
//! showing it in the device list. Open to any peer (only paired ones when
//! this device is hidden); reveals only the name, OS, app version and the
//! protocols it speaks.
//!
//! This protocol must stay readable by every version: Sharere 0.1.0 sent
//! `name, os, version` only, and since 0.2.0 a protocol list follows. Older
//! readers ignore the extra bytes; newer readers treat a hello without the
//! list as "speaks the 0.1.0 protocols".

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{bail, Context, Result};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};
use serde::{Deserialize, Serialize};

use crate::{netpath::PathKind, shared::Shared, store::Store, wire};

/// A hello is tiny; anything bigger is refused before it is read.
const MAX_HELLO: usize = 512;
/// How long an (unauthenticated) hello connection may take in total.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);

pub const ALPN: &[u8] = b"sharere/hello/1";
const MAX_NAME: usize = 64;
/// Protocol names kept from a peer's hello (more are ignored).
const MAX_PROTOCOLS: usize = 16;

/// The protocols Sharere 0.1.0 spoke (its hello didn't list them).
pub const V1_PROTOCOLS: [&[u8]; 3] = [b"sharere/pair/1", b"sharere/send/1", b"sharere/bench/1"];

/// The protocols this build accepts, besides hello itself.
pub fn supported_protocols() -> Vec<String> {
    [crate::pairing::ALPN, crate::proto::ALPN, crate::bench::ALPN]
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub name: String,
    pub os: String,
    pub version: String,
    /// Protocol names (ALPNs) the device accepts. Added in 0.2.0.
    pub protocols: Vec<String>,
}

/// A hello as Sharere 0.1.0 sent it.
#[derive(Deserialize)]
struct HelloV1 {
    name: String,
    os: String,
    version: String,
}

impl Hello {
    pub fn local(name: &str) -> Self {
        Self {
            name: clean_name(name),
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocols: supported_protocols(),
        }
    }

    /// Reads a hello in the current layout or the one 0.1.0 used.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(h) = postcard::from_bytes::<Hello>(bytes) {
            return Ok(h);
        }
        let v1: HelloV1 = postcard::from_bytes(bytes)?;
        Ok(Self {
            name: v1.name,
            os: v1.os,
            version: v1.version,
            protocols: V1_PROTOCOLS.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect(),
        })
    }

    /// Whether this device can receive transfers from us.
    pub fn can_receive(&self) -> bool {
        let ours = String::from_utf8_lossy(crate::proto::ALPN);
        self.protocols.iter().any(|p| *p == ours)
    }

    fn sanitized(self) -> Self {
        Self {
            name: clean_name(&self.name),
            os: clean_name(&self.os),
            version: clean_name(&self.version),
            protocols: self.protocols.iter().take(MAX_PROTOCOLS).map(|p| clean_name(p)).collect(),
        }
    }
}

/// Strip control and invisible formatting characters and cap the length,
/// so a peer can't mess up (or disguise itself in) the UI.
pub fn clean_name(s: &str) -> String {
    let s: String =
        s.chars().filter(|c| !c.is_control() && !crate::sanitize::is_deceptive(*c)).take(MAX_NAME).collect();
    let s = s.trim().to_string();
    if s.is_empty() {
        "Unnamed device".into()
    } else {
        s
    }
}

/// Ask `id` who it is. Also returns the address the answer came from, which
/// may differ from the ones given (iroh tries every address it knows).
/// And how the connection went (same network, direct, relay).
pub async fn query(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    my_name: &str,
) -> Result<(Hello, Option<SocketAddr>, Option<PathKind>)> {
    let id = addr.id;
    let conn = wire::connect(endpoint, addr, ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    wire::write_frame(&mut send, &Hello::local(my_name)).await?;
    send.finish()?;
    let reply = wire::read_bytes_max(&mut recv, MAX_HELLO).await?.context("peer closed the stream unexpectedly")?;
    let reply = Hello::decode(&reply)?;
    // A hello through a relay is also a chance to find a direct path, while
    // nothing else is going on; the address found is kept for next time.
    crate::direct::settle_hello(endpoint, &conn).await;
    let used = selected_ip(&conn);
    let path = PathKind::of(&conn);
    conn.close(0u32.into(), b"bye");
    if conn.remote_id() != id {
        bail!("connected to the wrong device");
    }
    Ok((reply.sanitized(), used, path))
}

/// The IP address the connection currently uses on the other side.
fn selected_ip(conn: &iroh::endpoint::Connection) -> Option<SocketAddr> {
    conn.paths().iter().find(|p| p.is_selected()).and_then(|p| match p.remote_addr() {
        iroh::TransportAddr::Ip(a) => Some(*a),
        _ => None,
    })
}

#[derive(Clone)]
pub struct HelloHandler {
    shared: Arc<Shared>,
    store: Arc<Store>,
}

impl HelloHandler {
    pub fn new(shared: Arc<Shared>, store: Arc<Store>) -> Self {
        Self { shared, store }
    }
}

impl std::fmt::Debug for HelloHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HelloHandler")
    }
}

impl ProtocolHandler for HelloHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        // A hidden device stays silent towards devices it isn't paired with.
        if !self.shared.config.advertise && !self.store.is_paired(&conn.remote_id()) {
            conn.close(0u32.into(), b"bye");
            return Ok(());
        }
        // Strangers (only ever on this network: see `gate`) get a few
        // slots at once.
        let _slot = if self.store.is_paired(&conn.remote_id()) {
            None
        } else {
            match self.shared.strangers.clone().try_acquire_owned() {
                Ok(s) => Some(s),
                Err(_) => {
                    conn.close(0u32.into(), b"busy");
                    return Ok(());
                }
            }
        };
        // Open to anyone, so everything is small and time-limited.
        let mut me = Hello::local(&self.shared.device_name());
        me.protocols = self.shared.config.announced_protocols.clone();
        let res = tokio::time::timeout(HELLO_DEADLINE, async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            // Their hello isn't used, only checked to be a hello at all.
            let theirs = wire::read_bytes_max(&mut recv, MAX_HELLO).await?.context("no hello")?;
            Hello::decode(&theirs)?;
            wire::write_frame(&mut send, &me).await?;
            send.finish()?;
            // Let the reply reach the peer (it closes first), but don't
            // keep the connection open beyond the deadline.
            conn.closed().await;
            anyhow::Ok(())
        })
        .await;
        if matches!(res, Ok(Ok(()))) && self.store.is_paired(&conn.remote_id()) {
            if let Some(from) = selected_ip(&conn) {
                let mut knocks = self.shared.knocks.lock().unwrap();
                if knocks.len() < 64 {
                    knocks.insert(conn.remote_id(), from);
                }
                drop(knocks);
                self.shared.knocked.notify_one();
            }
        }
        conn.close(0u32.into(), b"bye");
        match res {
            Ok(Err(e)) => Err(AcceptError::from_boxed(e.into())),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Devices on 0.1.0 and newer ones must keep understanding each other's
    /// hello, or they would vanish from each other's device list.
    #[test]
    fn hello_is_readable_by_old_and_new_versions() {
        // 0.1.0 sent three strings.
        let old = postcard::to_allocvec(&("Old laptop", "windows", "0.1.0")).unwrap();
        let h = Hello::decode(&old).unwrap();
        assert_eq!((h.name.as_str(), h.version.as_str()), ("Old laptop", "0.1.0"));
        assert!(h.can_receive(), "0.1.0 speaks the current transfer protocol");

        // 0.1.0 reads ours with its own struct and ignores the new list.
        let new = postcard::to_allocvec(&Hello::local("New laptop")).unwrap();
        let seen_by_old: HelloV1 = postcard::from_bytes(&new).unwrap();
        assert_eq!(seen_by_old.name, "New laptop");
        assert_eq!(seen_by_old.version, env!("CARGO_PKG_VERSION"));
        assert!(new.len() <= MAX_HELLO, "0.1.0 refuses hellos over {MAX_HELLO} bytes");

        // Newer readers get the list as sent.
        let mut later = Hello::local("Later laptop");
        later.protocols = vec!["sharere/send/2".into()];
        let h = Hello::decode(&postcard::to_allocvec(&later).unwrap()).unwrap();
        assert_eq!(h.protocols, ["sharere/send/2"]);
        assert!(!h.can_receive());
    }

    /// The largest hello this build can send still fits the limit every
    /// version enforces.
    #[test]
    fn longest_hello_fits() {
        let longest = Hello::local(&"\u{10348}".repeat(MAX_NAME));
        assert!(postcard::to_allocvec(&longest).unwrap().len() <= MAX_HELLO);
    }
}
