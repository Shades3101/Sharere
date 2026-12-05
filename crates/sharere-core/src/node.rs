//! The running Sharere node: one iroh endpoint, LAN discovery and the
//! protocol router.

use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use iroh::{
    endpoint::{presets, PortmapperConfig, QuicTransportConfig, VarInt},
    protocol::Router,
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::{bench, hello, identity};

/// mDNS service name: only Sharere devices answer on `_sharere._udp.local`.
pub const MDNS_SERVICE: &str = "sharere";

#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Where the identity key and settings live.
    pub data_dir: PathBuf,
    /// Human-friendly name shown to other devices.
    pub device_name: String,
    /// Per-stream QUIC receive window in bytes.
    pub stream_window: u32,
    /// Fixed UDP port to bind (0 = any). A fixed port helps firewall rules.
    pub port: u16,
}

impl NodeConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            device_name: default_device_name(),
            stream_window: 16 * 1024 * 1024,
            port: 0,
        }
    }
}

/// Default data directory, e.g. `~/Library/Application Support/Sharere`.
pub fn default_data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Sharere")
}

pub fn default_device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim_end_matches(".local").to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "Sharere device".to_string())
}

/// A Sharere device seen on the local network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: EndpointId,
    pub name: String,
    pub os: String,
    pub version: String,
    pub addrs: Vec<SocketAddr>,
}

pub type DeviceMap = BTreeMap<EndpointId, Device>;

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

struct Inner {
    router: Router,
    config: NodeConfig,
    devices_tx: watch::Sender<DeviceMap>,
    hello_inflight: Mutex<HashSet<EndpointId>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Node {
    pub async fn start(config: NodeConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)
            .with_context(|| format!("creating {}", config.data_dir.display()))?;
        let secret_key = identity::load_or_create(&config.data_dir)?;
        Self::start_with_key(config, secret_key).await
    }

    pub async fn start_with_key(config: NodeConfig, secret_key: SecretKey) -> Result<Self> {
        let transport = QuicTransportConfig::builder()
            .stream_receive_window(VarInt::from_u32(config.stream_window))
            .send_window(config.stream_window as u64 * 8)
            .build();

        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(secret_key)
            // Phase 1 is LAN-only: no relays, no gateway probing.
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
            .transport_config(transport);
        if config.port != 0 {
            builder = builder
                .bind_addr(SocketAddr::from(([0, 0, 0, 0], config.port)))
                .context("invalid bind address")?;
        }
        let endpoint = builder.bind().await.context("binding network endpoint")?;

        let mdns = MdnsAddressLookup::builder()
            .service_name(MDNS_SERVICE)
            .build(endpoint.id())
            .context("starting LAN discovery (mDNS)")?;
        endpoint
            .address_lookup()
            .context("address lookup unavailable")?
            .add(mdns.clone());

        let me = hello::Hello::local(&config.device_name);
        let router = Router::builder(endpoint)
            .accept(hello::ALPN, hello::HelloHandler::new(me))
            .accept(bench::ALPN, bench::BenchHandler)
            .spawn();

        let (devices_tx, _) = watch::channel(DeviceMap::new());
        let node = Node {
            inner: Arc::new(Inner {
                router,
                config,
                devices_tx,
                hello_inflight: Mutex::new(HashSet::new()),
                tasks: Mutex::new(Vec::new()),
            }),
        };

        let discovery = tokio::spawn(node.clone().run_discovery(mdns));
        node.inner.tasks.lock().unwrap().push(discovery);
        info!(id = %node.id(), "node started");
        Ok(node)
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint().id()
    }

    pub fn endpoint(&self) -> &Endpoint {
        self.inner.router.endpoint()
    }

    pub fn config(&self) -> &NodeConfig {
        &self.inner.config
    }

    /// Live view of nearby Sharere devices.
    pub fn devices(&self) -> watch::Receiver<DeviceMap> {
        self.inner.devices_tx.subscribe()
    }

    /// Local socket addresses this node is reachable on.
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint().addr().ip_addrs().copied().collect()
    }

    /// Best known address for `id`: the device's last mDNS addresses if we
    /// have them, otherwise just the ID (iroh then asks address lookup).
    pub fn addr_for(&self, id: EndpointId) -> EndpointAddr {
        match self.inner.devices_tx.borrow().get(&id) {
            Some(d) => ip_addr(id, &d.addrs),
            None => EndpointAddr::from(id),
        }
    }

    pub async fn shutdown(&self) {
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        if let Err(e) = self.inner.router.shutdown().await {
            warn!("shutdown: {e:#}");
        }
    }

    async fn run_discovery(self, mdns: MdnsAddressLookup) {
        let mut events = mdns.subscribe().await;
        while let Some(event) = events.next().await {
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => {
                    let id = endpoint_info.endpoint_id;
                    if id == self.id() {
                        continue;
                    }
                    let addrs = with_loopback(
                        endpoint_info.ip_addrs().copied().collect(),
                        &self.local_addrs(),
                    );
                    debug!(%id, ?addrs, "mDNS discovered");
                    // Known device: just refresh its addresses.
                    let known = self.inner.devices_tx.send_if_modified(|map| match map.get_mut(&id) {
                        Some(d) if d.addrs != addrs => {
                            d.addrs = addrs.clone();
                            true
                        }
                        _ => false,
                    });
                    let present = self.inner.devices_tx.borrow().contains_key(&id);
                    if known || present {
                        continue;
                    }
                    if !self.inner.hello_inflight.lock().unwrap().insert(id) {
                        continue;
                    }
                    let node = self.clone();
                    tokio::spawn(async move {
                        let res = tokio::time::timeout(
                            Duration::from_secs(5),
                            hello::query(
                                node.endpoint(),
                                ip_addr(id, &addrs),
                                &node.inner.config.device_name,
                            ),
                        )
                        .await;
                        node.inner.hello_inflight.lock().unwrap().remove(&id);
                        match res {
                            Ok(Ok(h)) => {
                                info!(%id, name = %h.name, "found device");
                                node.inner.devices_tx.send_modify(|map| {
                                    map.insert(
                                        id,
                                        Device {
                                            id,
                                            name: h.name,
                                            os: h.os,
                                            version: h.version,
                                            addrs,
                                        },
                                    );
                                });
                            }
                            Ok(Err(e)) => debug!(%id, "hello failed: {e:#}"),
                            Err(_) => debug!(%id, "hello timed out"),
                        }
                    });
                }
                DiscoveryEvent::Expired { endpoint_id } => {
                    debug!(%endpoint_id, "mDNS expired");
                    self.inner.devices_tx.send_if_modified(|map| map.remove(&endpoint_id).is_some());
                }
                _ => {}
            }
        }
    }
}

fn ip_addr(id: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(id, addrs.iter().copied().map(TransportAddr::Ip))
}

/// If a peer advertises one of *our own* IPs, it runs on this machine: add
/// the loopback address too. macOS's Local Network privacy can silently drop
/// traffic to our own LAN IP, while loopback always works.
fn with_loopback(mut addrs: Vec<SocketAddr>, local: &[SocketAddr]) -> Vec<SocketAddr> {
    let mine: HashSet<std::net::IpAddr> = local.iter().map(|a| a.ip()).collect();
    let extra: Vec<SocketAddr> = addrs
        .iter()
        .filter(|a| mine.contains(&a.ip()))
        .map(|a| match a {
            SocketAddr::V4(v4) => SocketAddr::from(([127, 0, 0, 1], v4.port())),
            SocketAddr::V6(v6) => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port())),
        })
        .collect();
    for e in extra {
        if !addrs.contains(&e) {
            addrs.insert(0, e);
        }
    }
    addrs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_added_only_for_own_ips() {
        let local: Vec<SocketAddr> = vec!["192.168.1.5:1111".parse().unwrap()];
        let same = with_loopback(vec!["192.168.1.5:2222".parse().unwrap()], &local);
        assert_eq!(same[0], "127.0.0.1:2222".parse::<SocketAddr>().unwrap());
        let other = with_loopback(vec!["192.168.1.9:2222".parse().unwrap()], &local);
        assert_eq!(other.len(), 1);
    }
}
