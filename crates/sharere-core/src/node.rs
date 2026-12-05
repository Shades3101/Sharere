//! The running Sharere node: one iroh endpoint, LAN discovery, pairing and
//! the protocol router.

use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use iroh::{
    address_lookup::memory::MemoryLookup,
    endpoint::{presets, Connection, PortmapperConfig, QuicTransportConfig, VarInt},
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

use crate::{
    bench,
    events::Event,
    hello, identity, pairing,
    proto::{self, close, TransferId},
    shared::Shared,
    store::{PairedDevice, Store},
    transfer::{self, ReceiveHandler, Selection},
};

/// mDNS service name: only Sharere devices answer on `_sharere._udp.local`.
pub const MDNS_SERVICE: &str = "sharere";
/// How often paired devices that mDNS can't see are probed directly.
const PROBE_INTERVAL: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Where the identity key and paired devices live.
    pub data_dir: PathBuf,
    /// Human-friendly name shown to other devices.
    pub device_name: String,
    /// Per-stream QUIC receive window in bytes.
    pub stream_window: u32,
    /// Fixed UDP port to bind (0 = any). A fixed port helps firewall rules.
    pub port: u16,
    /// Where received files are saved.
    pub download_dir: PathBuf,
    pub accept_mode: AcceptMode,
    /// Announce this device on the LAN. Turn off on public Wi-Fi.
    pub advertise: bool,
}

/// What to do with incoming transfers from paired devices. (Devices that
/// aren't paired can never send anything.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcceptMode {
    /// Accept automatically (they're your own devices).
    Auto,
    /// Emit [`Event::Incoming`] and wait for [`Node::respond`].
    Ask,
}

impl NodeConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            device_name: default_device_name(),
            stream_window: 16 * 1024 * 1024,
            port: 0,
            download_dir: default_download_dir(),
            accept_mode: AcceptMode::Auto,
            advertise: true,
        }
    }
}

/// Default data directory, e.g. `~/Library/Application Support/Sharere`.
pub fn default_data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("Sharere")
}

/// Default folder for received files, e.g. `~/Downloads/Sharere`.
pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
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

/// A device for the UI: paired devices (online or not) plus unpaired
/// Sharere devices currently on the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: EndpointId,
    pub name: String,
    pub os: String,
    pub version: String,
    pub addrs: Vec<SocketAddr>,
    pub paired: bool,
    pub online: bool,
}

pub type DeviceMap = BTreeMap<EndpointId, Device>;

/// A device we've talked to recently.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Nearby {
    name: String,
    os: String,
    version: String,
    addrs: Vec<SocketAddr>,
    /// Found by direct probe (not mDNS): re-checked every probe cycle.
    probed: bool,
}

type NearbyMap = BTreeMap<EndpointId, Nearby>;

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

struct Inner {
    router: Router,
    memory: MemoryLookup,
    shared: Arc<Shared>,
    store: Arc<Store>,
    nearby_tx: watch::Sender<NearbyMap>,
    devices_tx: watch::Sender<DeviceMap>,
    hello_inflight: Mutex<HashSet<EndpointId>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Node {
    pub async fn start(config: NodeConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir).with_context(|| format!("creating {}", config.data_dir.display()))?;
        let secret_key = identity::load_or_create(&config.data_dir)?;
        Self::start_with_key(config, secret_key).await
    }

    pub async fn start_with_key(config: NodeConfig, secret_key: SecretKey) -> Result<Self> {
        let store = Arc::new(Store::open(&config.data_dir)?);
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
            builder =
                builder.bind_addr(SocketAddr::from(([0, 0, 0, 0], config.port))).context("invalid bind address")?;
        }
        let endpoint = builder.bind().await.context("binding network endpoint")?;

        // Saved addresses of paired devices, tried when mDNS is blocked.
        let memory = MemoryLookup::new();
        for d in store.list() {
            if !d.last_addrs.is_empty() {
                memory.add_endpoint_info(ip_addr(d.id, &d.last_addrs));
            }
        }
        let lookup = endpoint.address_lookup().context("address lookup unavailable")?;
        lookup.add(memory.clone());
        let mdns = MdnsAddressLookup::builder()
            .service_name(MDNS_SERVICE)
            .advertise(config.advertise)
            .build(endpoint.id())
            .context("starting LAN discovery (mDNS)")?;
        lookup.add(mdns.clone());

        let me = hello::Hello::local(&config.device_name);
        cleanup_stale_partials(&config.download_dir);
        let my_id = endpoint.id();
        let shared = Shared::new(config);
        let router = Router::builder(endpoint)
            .accept(hello::ALPN, hello::HelloHandler::new(me))
            .accept(pairing::ALPN, pairing::PairHandler { shared: shared.clone(), store: store.clone(), my_id })
            .accept(proto::ALPN, PairedOnly { store: store.clone(), inner: ReceiveHandler::new(shared.clone()) })
            .accept(bench::ALPN, PairedOnly { store: store.clone(), inner: bench::BenchHandler })
            .spawn();

        let node = Node {
            inner: Arc::new(Inner {
                router,
                memory,
                shared,
                store,
                nearby_tx: watch::channel(NearbyMap::new()).0,
                devices_tx: watch::channel(DeviceMap::new()).0,
                hello_inflight: Mutex::new(HashSet::new()),
                tasks: Mutex::new(Vec::new()),
            }),
        };
        node.rebuild_devices();
        let tasks = vec![
            tokio::spawn(node.clone().run_discovery(mdns)),
            tokio::spawn(node.clone().run_device_view()),
            tokio::spawn(node.clone().run_probe()),
        ];
        node.inner.tasks.lock().unwrap().extend(tasks);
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
        &self.inner.shared.config
    }

    /// Transfer and pairing events.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.shared.events.subscribe()
    }

    /// Live device list: paired devices plus nearby unpaired ones.
    pub fn devices(&self) -> watch::Receiver<DeviceMap> {
        self.inner.devices_tx.subscribe()
    }

    pub fn paired(&self) -> Vec<PairedDevice> {
        self.inner.store.list()
    }

    pub fn is_paired(&self, id: &EndpointId) -> bool {
        self.inner.store.is_paired(id)
    }

    /// Local socket addresses this node is reachable on.
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint().addr().ip_addrs().copied().collect()
    }

    /// Remembers direct addresses for a device, so it can be reached even
    /// when mDNS is blocked (saved addresses, tests, manual entry).
    pub fn remember_addrs(&self, id: EndpointId, addrs: &[SocketAddr]) {
        self.inner.memory.add_endpoint_info(ip_addr(id, addrs));
    }

    /// Best known address for `id`: current mDNS addresses if we have them,
    /// otherwise just the ID (iroh then asks the address lookups).
    pub fn addr_for(&self, id: EndpointId) -> EndpointAddr {
        match self.inner.nearby_tx.borrow().get(&id) {
            Some(d) if !d.addrs.is_empty() => ip_addr(id, &d.addrs),
            _ => EndpointAddr::from(id),
        }
    }

    // ── pairing ──

    /// Starts pairing with a device. Both screens show a 6-digit code
    /// ([`Event::PairCode`]); resolves once both users confirmed.
    pub async fn pair(&self, with: EndpointId) -> Result<PairedDevice> {
        if with == self.id() {
            bail!("can't pair with yourself");
        }
        let dev = pairing::pair(self.endpoint(), &self.inner.shared, &self.inner.store, self.addr_for(with)).await?;
        self.after_pairing(&dev);
        Ok(dev)
    }

    /// Answers a [`Event::PairCode`] prompt.
    pub fn confirm_pair(&self, pair_id: &str, accept: bool) -> bool {
        match self.inner.shared.pending_pairs.lock().unwrap().remove(pair_id) {
            Some(tx) => tx.send(accept).is_ok(),
            None => false,
        }
    }

    /// Removes a paired device. It can no longer send to this device.
    pub fn forget(&self, id: &EndpointId) -> Result<bool> {
        let removed = self.inner.store.remove(id)?;
        if removed {
            self.inner.memory.remove_endpoint_info(*id);
            self.inner.shared.emit(Event::PairedChanged);
        }
        Ok(removed)
    }

    fn after_pairing(&self, dev: &PairedDevice) {
        let addrs = self.inner.nearby_tx.borrow().get(&dev.id).map(|n| n.addrs.clone()).unwrap_or_default();
        if let Err(e) = self.inner.store.seen(&dev.id, None, &addrs) {
            warn!("saving device addresses: {e:#}");
        }
        self.inner.shared.emit(Event::PairedChanged);
    }

    // ── transfers ──

    /// Sends files/folders to a paired device and waits until done.
    pub async fn send_paths(&self, to: EndpointId, paths: &[PathBuf]) -> Result<TransferId> {
        let selection = transfer::collect(paths)?;
        self.send_selection(to, selection, None).await
    }

    /// Sends a short text (e.g. clipboard) to a paired device.
    pub async fn send_text(&self, to: EndpointId, text: String) -> Result<TransferId> {
        let empty = Selection { entries: vec![], sources: vec![], skipped: vec![] };
        self.send_selection(to, empty, Some(text)).await
    }

    pub async fn send_selection(
        &self,
        to: EndpointId,
        selection: Selection,
        text: Option<String>,
    ) -> Result<TransferId> {
        self.send_selection_with_id(to, selection, text, None).await
    }

    /// Like [`Node::send_selection`], reusing `id` so the receiver resumes
    /// from any partial files left by an interrupted attempt.
    pub async fn send_selection_with_id(
        &self,
        to: EndpointId,
        selection: Selection,
        text: Option<String>,
        id: Option<TransferId>,
    ) -> Result<TransferId> {
        let Some(dev) = self.inner.store.get(&to) else {
            bail!("this device isn't paired yet — pair with it first");
        };
        transfer::send(self.endpoint(), &self.inner.shared, self.addr_for(to), dev.name, selection, text, id).await
    }

    /// Accepts or declines a pending incoming transfer (hex id).
    pub fn respond(&self, id: &str, accept: bool) -> bool {
        parse_id(id).is_some_and(|id| self.inner.shared.respond(&id, accept))
    }

    /// Cancels a running transfer in either direction (hex id).
    pub fn cancel(&self, id: &str) -> bool {
        parse_id(id).is_some_and(|id| self.inner.shared.cancel(&id))
    }

    pub async fn shutdown(&self) {
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        // A graceful close waits for every connection to finish closing; an
        // abandoned attempt to reach an offline device can stall that for
        // minutes, so don't wait longer than a few seconds.
        match tokio::time::timeout(Duration::from_secs(3), self.inner.router.shutdown()).await {
            Ok(Err(e)) => warn!("shutdown: {e:#}"),
            Err(_) => debug!("shutdown timed out; closing anyway"),
            Ok(Ok(())) => {}
        }
    }

    // ── device discovery ──

    /// Says hello to a device and records it as nearby.
    async fn greet(&self, id: EndpointId, addrs: Vec<SocketAddr>, probed: bool) -> bool {
        if !self.inner.hello_inflight.lock().unwrap().insert(id) {
            return false;
        }
        let addr = if addrs.is_empty() { EndpointAddr::from(id) } else { ip_addr(id, &addrs) };
        let res =
            tokio::time::timeout(HELLO_TIMEOUT, hello::query(self.endpoint(), addr, &self.config().device_name)).await;
        self.inner.hello_inflight.lock().unwrap().remove(&id);
        match res {
            Ok(Ok(h)) => {
                debug!(%id, name = %h.name, probed, "device is reachable");
                if let Err(e) = self.inner.store.seen(&id, Some(&h.name), &addrs) {
                    warn!("updating paired device: {e:#}");
                }
                self.inner.nearby_tx.send_modify(|m| {
                    m.insert(id, Nearby { name: h.name, os: h.os, version: h.version, addrs, probed });
                });
                true
            }
            Ok(Err(e)) => {
                debug!(%id, "hello failed: {e:#}");
                false
            }
            Err(_) => {
                debug!(%id, "hello timed out");
                false
            }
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
                    let addrs = with_loopback(endpoint_info.ip_addrs().copied().collect(), &self.local_addrs());
                    let updated = self.inner.nearby_tx.send_if_modified(|m| match m.get_mut(&id) {
                        Some(d) if d.addrs != addrs || d.probed => {
                            d.addrs = addrs.clone();
                            d.probed = false;
                            true
                        }
                        _ => false,
                    });
                    if updated {
                        let _ = self.inner.store.seen(&id, None, &addrs);
                    }
                    if self.inner.nearby_tx.borrow().contains_key(&id) {
                        continue;
                    }
                    let node = self.clone();
                    tokio::spawn(async move {
                        node.greet(id, addrs, false).await;
                    });
                }
                DiscoveryEvent::Expired { endpoint_id } => {
                    debug!(%endpoint_id, "mDNS expired");
                    self.inner.nearby_tx.send_if_modified(|m| m.remove(&endpoint_id).is_some());
                }
                _ => {}
            }
        }
    }

    /// Finds paired devices that mDNS can't see (multicast blocked, etc.) by
    /// trying their saved addresses directly.
    async fn run_probe(self) {
        loop {
            tokio::time::sleep(PROBE_INTERVAL).await;
            let nearby = self.inner.nearby_tx.borrow().clone();
            for dev in self.inner.store.list() {
                match nearby.get(&dev.id) {
                    Some(n) if !n.probed => continue, // mDNS has it
                    Some(_) => {
                        if !self.greet(dev.id, dev.last_addrs.clone(), true).await {
                            self.inner.nearby_tx.send_if_modified(|m| m.remove(&dev.id).is_some());
                        }
                    }
                    None if !dev.last_addrs.is_empty() => {
                        self.greet(dev.id, dev.last_addrs.clone(), true).await;
                    }
                    None => {}
                }
            }
        }
    }

    /// Keeps `devices` = paired ∪ nearby up to date.
    async fn run_device_view(self) {
        let mut nearby = self.inner.nearby_tx.subscribe();
        let mut paired = self.inner.store.subscribe();
        loop {
            tokio::select! {
                r = nearby.changed() => if r.is_err() { return },
                r = paired.changed() => if r.is_err() { return },
            }
            self.rebuild_devices();
        }
    }

    fn rebuild_devices(&self) {
        let nearby = self.inner.nearby_tx.borrow().clone();
        let mut map = DeviceMap::new();
        for p in self.inner.store.list() {
            let n = nearby.get(&p.id);
            map.insert(
                p.id,
                Device {
                    id: p.id,
                    name: n.map(|n| n.name.clone()).unwrap_or(p.name),
                    os: n.map(|n| n.os.clone()).unwrap_or(p.os),
                    version: n.map(|n| n.version.clone()).unwrap_or_default(),
                    addrs: n.map(|n| n.addrs.clone()).unwrap_or(p.last_addrs),
                    paired: true,
                    online: n.is_some(),
                },
            );
        }
        for (id, n) in nearby {
            map.entry(id).or_insert(Device {
                id,
                name: n.name,
                os: n.os,
                version: n.version,
                addrs: n.addrs,
                paired: false,
                online: true,
            });
        }
        self.inner.devices_tx.send_if_modified(|cur| {
            if *cur != map {
                *cur = map;
                true
            } else {
                false
            }
        });
    }
}

/// Only paired devices may use the wrapped protocol; everyone else is
/// disconnected before a single message is read.
#[derive(Clone)]
struct PairedOnly<H> {
    store: Arc<Store>,
    inner: H,
}

impl<H> std::fmt::Debug for PairedOnly<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairedOnly")
    }
}

impl<H: ProtocolHandler> ProtocolHandler for PairedOnly<H> {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if !self.store.is_paired(&conn.remote_id()) {
            debug!(peer = %conn.remote_id(), "rejected: not paired");
            conn.close(close::NOT_PAIRED.into(), b"not paired");
            return Err(AcceptError::NotAllowed { meta: Default::default() });
        }
        self.inner.accept(conn).await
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

pub fn parse_id(hex: &str) -> Option<TransferId> {
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Deletes partial downloads untouched for 7 days.
fn cleanup_stale_partials(download_dir: &std::path::Path) {
    let Ok(dir) = std::fs::read_dir(download_dir.join(transfer::PARTIAL_DIR)) else { return };
    let week = Duration::from_secs(7 * 24 * 3600);
    for e in dir.flatten() {
        let old =
            e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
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

    #[test]
    fn parse_id_roundtrip() {
        let id = [0xab; 16];
        assert_eq!(parse_id(&crate::proto::hex(&id)), Some(id));
        assert_eq!(parse_id("zz"), None);
        assert_eq!(parse_id(&"g".repeat(32)), None);
    }
}
