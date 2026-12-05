//! `sharere/hello/1`: tiny handshake to learn a device's name before
//! showing it in the device list. Open to any peer; reveals only the name,
//! OS and app version.

use anyhow::{bail, Result};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};
use serde::{Deserialize, Serialize};

use crate::wire;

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
        Self {
            name: clean_name(&self.name),
            os: clean_name(&self.os),
            version: clean_name(&self.version),
        }
    }
}

/// Strip control characters and cap length so a peer can't mess up the UI.
pub fn clean_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let s = s.trim().to_string();
    if s.is_empty() {
        "Unnamed device".into()
    } else {
        s
    }
}

/// Ask `id` who it is.
pub async fn query(endpoint: &Endpoint, addr: EndpointAddr, my_name: &str) -> Result<Hello> {
    let id = addr.id;
    let conn = endpoint.connect(addr, ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    wire::write_frame(&mut send, &Hello::local(my_name)).await?;
    send.finish()?;
    let reply: Hello = wire::expect_frame(&mut recv).await?;
    conn.close(0u32.into(), b"bye");
    if conn.remote_id() != id {
        bail!("connected to the wrong device");
    }
    Ok(reply.sanitized())
}

#[derive(Debug, Clone)]
pub struct HelloHandler {
    me: Hello,
}

impl HelloHandler {
    pub fn new(me: Hello) -> Self {
        Self { me }
    }
}

impl ProtocolHandler for HelloHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let res: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let _theirs: Hello = wire::expect_frame(&mut recv).await?;
            wire::write_frame(&mut send, &self.me).await?;
            send.finish()?;
            conn.closed().await;
            Ok(())
        }
        .await;
        res.map_err(|e| AcceptError::from_boxed(e.into()))
    }
}
