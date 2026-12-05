//! `sharere/hello/1`: tiny handshake to learn a device's name before
//! showing it in the device list. Open to any peer (only paired ones when
//! this device is hidden); reveals only the name, OS and app version.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{bail, Result};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};
use serde::{Deserialize, Serialize};

use crate::{shared::Shared, store::Store, wire};

/// A hello is tiny; anything bigger is refused before it is read.
const MAX_HELLO: usize = 512;
/// How long an (unauthenticated) hello connection may take in total.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);

pub const ALPN: &[u8] = b"sharere/hello/1";
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub name: String,
    pub os: String,
    pub version: String,
}

impl Hello {
    pub fn local(name: &str) -> Self {
        Self {
            name: clean_name(name),
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn sanitized(self) -> Self {
        Self { name: clean_name(&self.name), os: clean_name(&self.os), version: clean_name(&self.version) }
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
pub async fn query(endpoint: &Endpoint, addr: EndpointAddr, my_name: &str) -> Result<(Hello, Option<SocketAddr>)> {
    let id = addr.id;
    let conn = wire::connect(endpoint, addr, ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    wire::write_frame(&mut send, &Hello::local(my_name)).await?;
    send.finish()?;
    let reply: Hello = wire::expect_frame_max(&mut recv, MAX_HELLO).await?;
    let used = conn.paths().iter().find(|p| p.is_selected()).and_then(|p| match p.remote_addr() {
        iroh::TransportAddr::Ip(a) => Some(*a),
        _ => None,
    });
    conn.close(0u32.into(), b"bye");
    if conn.remote_id() != id {
        bail!("connected to the wrong device");
    }
    Ok((reply.sanitized(), used))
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
        // Open to anyone, so everything is small and time-limited.
        let me = Hello::local(&self.shared.device_name());
        let res = tokio::time::timeout(HELLO_DEADLINE, async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let _theirs: Hello = wire::expect_frame_max(&mut recv, MAX_HELLO).await?;
            wire::write_frame(&mut send, &me).await?;
            send.finish()?;
            // Let the reply reach the peer (it closes first), but don't
            // keep the connection open beyond the deadline.
            conn.closed().await;
            anyhow::Ok(())
        })
        .await;
        conn.close(0u32.into(), b"bye");
        match res {
            Ok(Err(e)) => Err(AcceptError::from_boxed(e.into())),
            _ => Ok(()),
        }
    }
}
