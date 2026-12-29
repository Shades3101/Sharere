//! The running Sharere node: one iroh endpoint, LAN discovery, pairing and
//! the protocol router.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use iroh::{
    address_lookup::memory::MemoryLookup,
    endpoint::{presets, BindOpts, Connection, IdleTimeout, PortmapperConfig, QuicTransportConfig, VarInt},
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr,
};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch, Semaphore};
use tracing::{debug, info, warn};

use crate::{
    bench,
    events::{Event, TransferInfo},
    gate::Gate,
    hello, identity,
    invite::{self, Invite, Invites},
    netpath::PathKind,
    pairing,
    proto::{self, close, TransferId, DATA_STREAMS},
    shared::{Live, Shared},
    store::{PairedDevice, Store},
    transfer::{self, ReceiveHandler, Selection, Skipped, TransferError},
};

/// mDNS service name: only Sharere devices answer on `_sharere._udp.local`.
pub const MDNS_SERVICE: &str = "sharere";
/// The discovery group tests use (see [`NodeConfig::mdns_service`]).
pub const TEST_MDNS_SERVICE: &str = "sharere-test";
/// How often devices shown by mDNS are checked to still be announced.
const PRESENCE_EVERY: Duration = Duration::from_secs(60);
/// How often devices ask the network who's there. The library's default
/// (0.7 s) is meant for interactive apps; every 3 s still shows a new
/// device within a few seconds, a closed one disappears after about 10 s,
/// and it sends about 4 times fewer mDNS packets.
const MDNS_CADENCE: Duration = Duration::from_secs(3);
/// How often paired devices that mDNS can't see are probed directly.
const PROBE_INTERVAL: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(4);
/// At most this many hellos run at once (spoofed mDNS floods can't make us
/// dial thousands of addresses).
const MAX_CONCURRENT_GREETS: usize = 8;
/// Unpaired devices we track at most (the "Nearby" list).
const MAX_UNPAIRED_NEARBY: usize = 64;
/// Hellos to unknown devices that may be queued at once; more are dropped.
const MAX_PENDING_GREETS: usize = 32;
/// Announced-but-silent devices remembered for a retry.
const MAX_UNANSWERED: usize = 256;
/// Devices only reachable by probing (mDNS blocked) are re-checked every
/// this many probe rounds.
const RECHECK_EVERY: u32 = 4;
/// Longest gap between tries for a device that doesn't answer.
const MAX_RETRY_GAP: Duration = Duration::from_secs(120);
/// Minimum time between hellos to the same known device.
const REGREET_INTERVAL: Duration = Duration::from_secs(10);
/// How long a send waits for a device to show up before connecting anyway.
const DISCOVERY_WAIT: Duration = Duration::from_secs(4);
/// Hellos to paired devices that may be on another network (found through
/// address lookup and maybe a relay) get longer.
const HELLO_TIMEOUT_INTERNET: Duration = Duration::from_secs(10);
/// Unread incoming data allowed per stream. The QUIC library ends the whole
/// connection when one stream has more than 1024 separate pieces waiting
/// (noq#891). With 16 MiB that happened on slow lines with long delays;
/// this is few enough packets that random loss can't get there, and still
/// enough for full speed on all but very long, very fast connections.
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
/// Connection-wide limit on unread incoming data.
const CONNECTION_WINDOW: u32 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Where the identity key and paired devices live.
    pub data_dir: PathBuf,
    /// Human-friendly name shown to other devices.
    pub device_name: String,
    /// Per-stream QUIC receive window in bytes.
    pub stream_window: u32,
    /// UDP port to bind. 0 = a port chosen once per device and remembered,
    /// so saved addresses stay valid across restarts.
    pub port: u16,
    /// Where received files are saved.
    pub download_dir: PathBuf,
    pub accept_mode: AcceptMode,
    /// Announce this device on the LAN and talk to unknown devices. When
    /// off, only already-paired devices are contacted.
    pub advertise: bool,
    /// Protocols this device says it speaks in its hello. Always
    /// [`hello::supported_protocols`]; tests change it to act as another
    /// version.
    #[doc(hidden)]
    pub announced_protocols: Vec<String>,
    /// Tests: report this as the reason a transfer is slow, without
    /// measuring, and look this often.
    #[doc(hidden)]
    pub slow_test: Option<(crate::proto::SlowReason, Duration)>,
    /// The LAN discovery group: devices only see others in the same one.
    /// [`MDNS_SERVICE`] normally; tests use their own (or set
    /// `SHARERE_MDNS_SERVICE`) so their throwaway devices never show up in
    /// real apps on the network.
    pub mdns_service: String,
    /// How often to check that devices mDNS showed are still announced.
    #[doc(hidden)]
    pub presence_every: Duration,
    /// Whether paired devices can be reached on other networks.
    pub internet: Internet,
}

/// Reaching paired devices on other networks ("Send over the internet").
#[derive(Debug, Clone, Default)]
pub enum Internet {
    /// This network only: no relays, nothing published (Phase 1).
    #[default]
    Off,
    /// n0's free public relays, and this device's relay published (signed,
    /// under its device ID) to n0's address lookup so paired devices can
    /// find it. Direct IP addresses are not published.
    Public,
    /// Tests: these relays only, no address lookup, the relays'
    /// certificates not checked. `relay_only` turns off direct connections.
    #[cfg(feature = "test-relay")]
    #[doc(hidden)]
    Test { relays: iroh::RelayMap, relay_only: bool },
}

impl Internet {
    pub fn is_on(&self) -> bool {
        !matches!(self, Internet::Off)
    }
}

/// What to do with incoming transfers from paired devices. (Devices that
/// aren't paired can never send anything.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcceptMode {
    /// Accept automatically from devices set to (`PairedDevice::auto_accept`);
    /// ask for the others.
    Auto,
    /// Ask for every device: emit [`Event::Incoming`] and wait for
    /// [`Node::respond`].
    Ask,
}

impl NodeConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            device_name: default_device_name(),
            stream_window: STREAM_WINDOW,
            port: 0,
            download_dir: default_download_dir(),
            accept_mode: AcceptMode::Auto,
            advertise: true,
            announced_protocols: hello::supported_protocols(),
            slow_test: None,
            mdns_service: std::env::var("SHARERE_MDNS_SERVICE")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| if cfg!(test) { TEST_MDNS_SERVICE } else { MDNS_SERVICE }.to_string()),
            presence_every: PRESENCE_EVERY,
            internet: Internet::Off,
        }
    }
}

/// Default data directory, e.g. `~/Library/Application Support/Sharere`.
/// On Windows this is the *local* (non-roaming) app data folder, so the
/// device identity is never copied to another PC by a roaming profile.
pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir().or_else(dirs::data_dir).unwrap_or_else(|| PathBuf::from(".")).join("Sharere")
}

/// Default folder for received files, e.g. `~/Downloads/Sharere`.
pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Sharere")
}

pub fn default_device_name() -> String {
    // macOS has a friendly name ("Sam's MacBook Pro") next to the host
    // name ("Sams-MacBook-Pro").
    #[cfg(target_os = "macos")]
    if let Some(name) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return name;
    }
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
    /// Paired, and its files are accepted without asking (unless the
    /// global "ask before receiving" setting is on).
    #[serde(default)]
    pub auto_accept: bool,
    pub online: bool,
    /// False when the device's Sharere can't receive from this one (a
    /// different protocol version): one of them needs an update.
    pub compatible: bool,
    /// How it was last reached, while online.
    #[serde(default)]
    pub path: Option<PathKind>,
}

pub type DeviceMap = BTreeMap<EndpointId, Device>;

/// A device that answered a hello recently.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Nearby {
    name: String,
    os: String,
    version: String,
    /// Whether it can receive transfers from this build.
    can_receive: bool,
    /// Addresses it announced (or that were probed).
    addrs: Vec<SocketAddr>,
    /// Its info tag (see [`info_tag`]) when the hello was made: a changed
    /// tag means a changed name, version or protocols, so say hello again.
    tag: Option<String>,
    /// The address its last hello actually came from: the only one saved.
    proven: Vec<SocketAddr>,
    /// Found by direct probe (not mDNS): re-checked every probe cycle.
    probed: bool,
    /// How its last hello reached it.
    path: Option<PathKind>,
}

type NearbyMap = BTreeMap<EndpointId, Nearby>;

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

struct Inner {
    router: Router,
    memory: MemoryLookup,
    /// This device's open invite and the devices admitted through it.
    invites: Arc<Invites>,
    shared: Arc<Shared>,
    store: Arc<Store>,
    nearby_tx: watch::Sender<NearbyMap>,
    devices_tx: watch::Sender<DeviceMap>,
    hello_inflight: Mutex<HashSet<EndpointId>>,
    /// Last hello attempt per device (rate limit).
    last_greet: Mutex<HashMap<EndpointId, Instant>>,
    /// Devices mDNS announced but that didn't answer yet: retried by the
    /// probe loop until they do, or mDNS says they're gone.
    unanswered: Mutex<HashMap<EndpointId, Vec<SocketAddr>>>,
    /// Devices that didn't answer: when to try next, and the current gap.
    retry_at: Mutex<HashMap<EndpointId, (Instant, Duration)>>,
    greet_slots: Semaphore,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Held while the node runs: one node per data folder.
    lock: Mutex<Option<std::fs::File>>,
}

/// Takes the data folder's lock file so two Sharere processes (say the app
/// and the command-line tool) never run with the same identity at once.
fn lock_data_dir(dir: &Path) -> Result<std::fs::File> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .with_context(|| format!("opening {}", dir.join("lock").display()))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "Sharere is already running on this computer with the same data folder ({}). \
             Quit the other copy first (or use --data-dir for a separate test identity).",
            dir.display()
        ),
        Err(std::fs::TryLockError::Error(e)) => Err(e).context("locking the data folder"),
    }
}

/// The device's UDP port: chosen once at random and remembered.
/// Ports a node in this process has just shut down and may still hold.
static RELEASING: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

fn persistent_port(dir: &Path) -> u16 {
    let path = dir.join("port");
    if let Some(p) = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u16>().ok()) {
        if p >= 1024 {
            return p;
        }
    }
    let p = 20000 + (rand::random::<u16>() % 40000);
    let _ = std::fs::write(&path, p.to_string());
    p
}

impl Node {
    pub async fn start(config: NodeConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir).with_context(|| format!("creating {}", config.data_dir.display()))?;
        let lock = lock_data_dir(&config.data_dir)?;
        let secret_key = identity::load_or_create(&config.data_dir)?;
        Self::start_inner(config, secret_key, lock).await
    }

    pub async fn start_with_key(config: NodeConfig, secret_key: SecretKey) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir).with_context(|| format!("creating {}", config.data_dir.display()))?;
        let lock = lock_data_dir(&config.data_dir)?;
        Self::start_inner(config, secret_key, lock).await
    }

    async fn start_inner(config: NodeConfig, secret_key: SecretKey, lock: std::fs::File) -> Result<Self> {
        let store = Arc::new(Store::open(&config.data_dir)?);
        let transport = QuicTransportConfig::builder()
            .stream_receive_window(VarInt::from_u32(config.stream_window))
            // Bound what one peer can make us buffer: a connection-wide
            // window and only the streams our protocols actually use.
            .receive_window(VarInt::from_u32(CONNECTION_WINDOW.max(config.stream_window)))
            // (the speed test uses one bidirectional stream per data stream)
            .max_concurrent_bidi_streams(VarInt::from_u32(DATA_STREAMS as u32 + 2))
            .max_concurrent_uni_streams(VarInt::from_u32(DATA_STREAMS as u32 + 2))
            .send_window(config.stream_window as u64 * 8)
            // Notice a vanished peer (crash, sleep, Wi-Fi gone) within ~15 s.
            .max_idle_timeout(IdleTimeout::try_from(Duration::from_secs(15)).ok())
            .keep_alive_interval(Duration::from_secs(4))
            .build();

        let invites = Arc::new(Invites::default());
        let gate = Gate::new(store.clone(), invites.clone());
        #[cfg(feature = "test-relay")]
        let relay_only = matches!(config.internet, Internet::Test { relay_only: true, .. });
        #[cfg(not(feature = "test-relay"))]
        let relay_only = false;
        // Troubleshooting: `SHARERE_RELAY_ONLY=1` turns off direct
        // connections, to try the relay path between two copies on one
        // computer. Only with "Send over the internet" on.
        let relay_only = relay_only
            || (matches!(config.internet, Internet::Public)
                && std::env::var("SHARERE_RELAY_ONLY").is_ok_and(|v| !v.is_empty() && v != "0"));
        let builder = |port: u16| -> Result<iroh::endpoint::Builder> {
            let mut b = Endpoint::builder(presets::Minimal)
                .secret_key(secret_key.clone())
                .hooks(gate.clone())
                .user_data_for_address_lookup(info_tag(&config.device_name, &config.announced_protocols))
                .transport_config(transport.clone());
            b = match &config.internet {
                // This network only: no relays, no gateway probing.
                Internet::Off => b.relay_mode(RelayMode::Disabled).portmapper_config(PortmapperConfig::Disabled),
                // Relays, and asking the router to forward a port (helps
                // direct connections across networks).
                Internet::Public => b.relay_mode(RelayMode::Default),
                #[cfg(feature = "test-relay")]
                Internet::Test { relays, .. } => b
                    .relay_mode(RelayMode::Custom(relays.clone()))
                    .portmapper_config(PortmapperConfig::Disabled)
                    .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify()),
            };
            if relay_only {
                return Ok(b.clear_ip_transports());
            }
            if port != 0 {
                // IPv6 is optional: some machines have it switched off.
                b = b
                    .bind_addr(SocketAddr::from(([0, 0, 0, 0], port)))
                    .context("invalid bind address")?
                    .bind_addr_with_opts(
                        SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)),
                        BindOpts::default().set_is_required(false),
                    )
                    .context("invalid bind address")?;
            }
            Ok(b)
        };
        let port = if config.port != 0 { config.port } else { persistent_port(&config.data_dir) };
        // Only a port a node in this process just let go of is worth
        // waiting for (the app restarts its network side when visibility
        // changes); anything else holding it won't let go.
        let releasing = RELEASING.lock().unwrap().contains(&port);
        let mut tries = 0;
        let endpoint = loop {
            match builder(port)?.bind().await {
                Ok(e) => break e,
                Err(e) if releasing && tries < 15 => {
                    debug!(port, "usual port still in use ({e}); retrying");
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(e) => {
                    warn!(port, "couldn't use the usual port ({e}); using a new one");
                    let e = builder(0)?.bind().await.context("binding network endpoint")?;
                    // Remember the new port, so the next start uses one that works.
                    let new = e.addr().ip_addrs().next().map(|a| a.port());
                    if let (Some(new), 0) = (new, config.port) {
                        let _ = std::fs::write(config.data_dir.join("port"), new.to_string());
                    }
                    break e;
                }
            }
        };
        RELEASING.lock().unwrap().remove(&port);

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
            .service_name(config.mdns_service.clone())
            .advertise(config.advertise)
            .discovery_cadence(MDNS_CADENCE)
            .build(endpoint.id())
            .context("starting LAN discovery (mDNS)")?;
        lookup.add(mdns.clone());
        if matches!(config.internet, Internet::Public) {
            add_internet_lookup(&endpoint, lookup);
        }

        transfer::cleanup_stale_partials(&config.download_dir, &HashSet::new());
        let my_id = endpoint.id();
        let shared = Shared::new(config);
        let router = Router::builder(endpoint)
            .incoming_filter(gate.filter())
            .accept(hello::ALPN, hello::HelloHandler::new(shared.clone(), store.clone()))
            .accept(
                pairing::ALPN,
                pairing::PairHandler { shared: shared.clone(), store: store.clone(), my_id, invites: invites.clone() },
            )
            .accept(invite::ALPN, invite::InviteHandler { invites: invites.clone(), shared: shared.clone() })
            .accept(
                proto::ALPN,
                PairedOnly {
                    shared: shared.clone(),
                    store: store.clone(),
                    inner: ReceiveHandler::new(shared.clone(), store.clone()),
                },
            )
            .accept(
                bench::ALPN,
                PairedOnly { shared: shared.clone(), store: store.clone(), inner: bench::BenchHandler },
            )
            .spawn();

        let node = Node {
            inner: Arc::new(Inner {
                router,
                memory,
                invites,
                shared,
                store,
                nearby_tx: watch::channel(NearbyMap::new()).0,
                devices_tx: watch::channel(DeviceMap::new()).0,
                hello_inflight: Mutex::new(HashSet::new()),
                last_greet: Mutex::new(HashMap::new()),
                unanswered: Mutex::new(HashMap::new()),
                retry_at: Mutex::new(HashMap::new()),
                greet_slots: Semaphore::new(MAX_CONCURRENT_GREETS),
                tasks: Mutex::new(Vec::new()),
                lock: Mutex::new(Some(lock)),
            }),
        };
        node.rebuild_devices();
        let tasks = vec![
            tokio::spawn(node.clone().run_presence(mdns.clone())),
            tokio::spawn(node.clone().run_discovery(mdns)),
            tokio::spawn(node.clone().run_device_view()),
            tokio::spawn(node.clone().run_probe()),
            tokio::spawn(node.clone().run_housekeeping()),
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

    /// Settings the node was started with (see [`Node::device_name`] for
    /// the current name).
    pub fn config(&self) -> &NodeConfig {
        &self.inner.shared.config
    }

    pub fn device_name(&self) -> String {
        self.inner.shared.device_name()
    }

    pub fn download_dir(&self) -> PathBuf {
        self.inner.shared.download_dir()
    }

    /// Applies name, download folder and accept mode without a restart.
    /// The global accept mode now in use.
    pub fn accept_mode(&self) -> AcceptMode {
        self.inner.shared.accept_mode()
    }

    pub fn update_settings(&self, device_name: String, download_dir: PathBuf, accept_mode: AcceptMode) {
        // Other devices see the new tag in the next announcement and ask
        // for the new name.
        self.endpoint()
            .set_user_data_for_address_lookup(Some(info_tag(&device_name, &self.config().announced_protocols)));
        self.inner.shared.set_live(Live { device_name, download_dir, accept_mode });
    }

    /// Transfer and pairing events.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.shared.events.subscribe()
    }

    /// Incoming offers still waiting for an answer (for a UI that opened
    /// after they arrived).
    pub fn pending_offers(&self) -> Vec<TransferInfo> {
        self.inner.shared.pending_offers()
    }

    /// Whether anything is going on that a restart would interrupt: a
    /// transfer running (or reconnecting), an offer waiting for an answer, a
    /// pairing code being compared, or an invite someone may be about to use.
    pub fn busy(&self) -> bool {
        self.inner.shared.running() > 0
            || !self.pending_offers().is_empty()
            || self.inner.shared.is_pairing()
            || self.inner.invites.in_use()
    }

    /// Bytes read again to rebuild checksums when transfers resumed (tests).
    #[doc(hidden)]
    pub fn reread_bytes(&self) -> u64 {
        self.inner.shared.memo.reread()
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

    /// Remembers a device's relay (tests; normally address lookup finds it).
    #[doc(hidden)]
    pub fn remember_relay(&self, id: EndpointId, relay: RelayUrl) {
        self.inner.memory.add_endpoint_info(EndpointAddr::from_parts(id, [TransportAddr::Relay(relay)]));
    }

    /// What this network lets through (for diagnostics). No addresses.
    pub fn network_summary(&self) -> String {
        crate::direct::describe(self.endpoint())
    }

    /// This device's home relay, once connected to one.
    pub fn home_relay(&self) -> Option<RelayUrl> {
        self.endpoint().addr().relay_urls().next().cloned()
    }

    /// Best known address for `id`: current addresses if it answered
    /// recently, otherwise just the ID (iroh then asks the address lookups:
    /// mDNS and saved addresses).
    pub fn addr_for(&self, id: EndpointId) -> EndpointAddr {
        match self.inner.nearby_tx.borrow().get(&id) {
            Some(d) if !d.addrs.is_empty() => ip_addr(id, &d.addrs),
            _ => EndpointAddr::from(id),
        }
    }

    /// Right after start-up, give discovery a moment to find `id` before
    /// connecting, so we use its current address.
    pub async fn wait_until_nearby(&self, id: EndpointId) {
        let mut rx = self.inner.nearby_tx.subscribe();
        let _ = tokio::time::timeout(DISCOVERY_WAIT, rx.wait_for(|m| m.contains_key(&id))).await;
    }

    // ── pairing ──

    /// Starts pairing with a device. Both screens show a 6-digit code
    /// ([`Event::PairCode`]); resolves once both users confirmed.
    pub async fn pair(&self, with: EndpointId) -> Result<PairedDevice> {
        if with == self.id() {
            bail!("can't pair with yourself");
        }
        self.wait_until_nearby(with).await;
        let path = self.inner.nearby_tx.borrow().get(&with).and_then(|n| n.path);
        if matches!(path, Some(PathKind::Direct | PathKind::Relay)) {
            bail!(
                "pairing this way only works on the same network: connect both devices to the same Wi-Fi, \
                 or pair with an invite (Pair with someone far away). After that they can send to each \
                 other over the internet"
            );
        }
        let dev =
            pairing::pair(self.endpoint(), &self.inner.shared, &self.inner.store, self.addr_for(with), false).await?;
        self.after_pairing(&dev);
        Ok(dev)
    }

    /// Makes an invite for pairing with someone on another network: one
    /// line of text for the user to send them. It works once, for
    /// [`invite::VALID_FOR`], and replaces any earlier invite.
    pub async fn create_invite(&self) -> Result<String> {
        if !self.config().internet.is_on() {
            bail!("turn on \"Send over the internet\" in Settings first: invites work over the internet");
        }
        // Include the relay when it's known: the other device then finds this
        // one without waiting for address lookup.
        let _ = tokio::time::timeout(Duration::from_secs(5), self.endpoint().online()).await;
        Ok(self.inner.invites.create(self.id(), self.home_relay()).encode())
    }

    /// The invite that is open now, if any, and how long it still works.
    pub fn open_invite(&self) -> Option<(String, Duration)> {
        self.inner.invites.current()
    }

    /// Stops the open invite from working.
    pub fn cancel_invite(&self) {
        self.inner.invites.cancel();
    }

    /// The device an invite comes from (to show before joining).
    pub fn invite_device(&self, invite: &str) -> Result<EndpointId> {
        Ok(Invite::parse(invite)?.id)
    }

    /// Pairs with the device that made `invite`, wherever it is: presents
    /// the invite, then pairs as usual (both screens show the 6-digit code,
    /// [`Event::PairCode`]).
    pub async fn join_invite(&self, invite: &str) -> Result<PairedDevice> {
        let invite = Invite::parse(invite)?;
        if invite.id == self.id() {
            bail!("this is your own invite: send it to the person you want to pair with");
        }
        if !self.config().internet.is_on() {
            bail!("turn on \"Send over the internet\" in Settings first: invites work over the internet");
        }
        if let Some(relay) = &invite.relay {
            self.remember_relay(invite.id, relay.clone());
        }
        invite::join(self.endpoint(), &invite).await?;
        let dev = pairing::pair(self.endpoint(), &self.inner.shared, &self.inner.store, invite.addr(), true).await?;
        self.after_pairing(&dev);
        Ok(dev)
    }

    /// Answers a [`Event::PairCode`] prompt. The new device's files will
    /// need a yes first; see [`Node::confirm_pair_own`].
    pub fn confirm_pair(&self, pair_id: &str, accept: bool) -> bool {
        self.confirm_pair_own(pair_id, accept, false)
    }

    /// Answers a [`Event::PairCode`] prompt. With `own` (the user said it
    /// is their own device), its files are accepted without asking.
    pub fn confirm_pair_own(&self, pair_id: &str, accept: bool, own: bool) -> bool {
        if accept && own && self.inner.shared.pending_pairs.lock().unwrap().contains_key(pair_id) {
            self.inner.shared.pair_own.lock().unwrap().insert(pair_id.to_string());
        }
        match self.inner.shared.pending_pairs.lock().unwrap().remove(pair_id) {
            Some(tx) => tx.send(accept).is_ok(),
            None => false,
        }
    }

    /// Sets whether files from a paired device are accepted without asking.
    /// Applies from the next offer; one already waiting for an answer keeps
    /// waiting. Returns false if the device isn't paired.
    pub fn set_auto_accept(&self, id: &EndpointId, auto_accept: bool) -> Result<bool> {
        let found = self.inner.store.set_auto_accept(id, auto_accept)?;
        if found {
            self.inner.shared.emit(Event::PairedChanged);
        }
        Ok(found)
    }

    /// Removes a paired device. It can no longer send to this device, and
    /// anything it is sending right now is stopped.
    pub fn forget(&self, id: &EndpointId) -> Result<bool> {
        let removed = self.inner.store.remove(id)?;
        if removed {
            self.inner.memory.remove_endpoint_info(*id);
            self.inner.shared.drop_peer(id);
            self.inner.shared.emit(Event::PairedChanged);
        }
        Ok(removed)
    }

    fn after_pairing(&self, dev: &PairedDevice) {
        let addrs = self.inner.nearby_tx.borrow().get(&dev.id).map(|n| n.proven.clone()).unwrap_or_default();
        if let Err(e) = self.inner.store.seen(&dev.id, None, &addrs) {
            warn!("saving device addresses: {e:#}");
        }
        self.inner.shared.emit(Event::PairedChanged);
    }

    // ── transfers ──

    /// Sends files/folders to a paired device and waits until done.
    pub async fn send_paths(&self, to: EndpointId, paths: &[PathBuf]) -> Result<TransferId> {
        self.send_paths_with_id(to, paths.to_vec(), rand::random(), |_| {}).await
    }

    /// Like [`Node::send_paths`] as transfer `id`. It can be cancelled from
    /// the moment this is called, also while the files are being scanned;
    /// `skipped` is told which items will be left out before sending starts.
    pub async fn send_paths_with_id(
        &self,
        to: EndpointId,
        paths: Vec<PathBuf>,
        id: TransferId,
        skipped: impl FnOnce(&[Skipped]),
    ) -> Result<TransferId> {
        let shared = &self.inner.shared;
        let cancel = shared.begin(id, to, true);
        let scan = tokio::task::spawn_blocking(move || transfer::collect(&paths));
        let selection = tokio::select! {
            r = scan => match r {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    shared.end(&id);
                    return Err(e);
                }
                Err(e) => {
                    shared.end(&id);
                    return Err(e.into());
                }
            },
            _ = cancel.wait() => return Err(self.cancelled_before_start(id)),
        };
        skipped(&selection.skipped);
        self.send_selection_with_id(to, selection, None, Some(id)).await
    }

    fn cancelled_before_start(&self, id: TransferId) -> anyhow::Error {
        self.inner.shared.end(&id);
        self.inner.shared.emit(Event::Cancelled { id: proto::hex(&id) });
        TransferError::Cancelled.into()
    }

    /// Sends a short text (e.g. clipboard) to a paired device.
    pub async fn send_text(&self, to: EndpointId, text: String) -> Result<TransferId> {
        self.send_selection(to, Selection::empty(), Some(text)).await
    }

    pub async fn send_selection(
        &self,
        to: EndpointId,
        selection: Selection,
        text: Option<String>,
    ) -> Result<TransferId> {
        self.send_selection_with_id(to, selection, text, None).await
    }

    /// Like [`Node::send_selection`] with a chosen transfer id. Reusing the
    /// id of an interrupted transfer resumes it.
    pub async fn send_selection_with_id(
        &self,
        to: EndpointId,
        selection: Selection,
        text: Option<String>,
        id: Option<TransferId>,
    ) -> Result<TransferId> {
        // Registered from the start, so Cancel works while we wait below.
        let id = id.unwrap_or_else(rand::random);
        let cancel = self.inner.shared.begin(id, to, true);
        let Some(dev) = self.inner.store.get(&to) else {
            self.inner.shared.end(&id);
            bail!("this device isn't paired yet — pair with it first");
        };
        tokio::select! {
            _ = self.wait_until_nearby(to) => {}
            _ = cancel.wait() => return Err(self.cancelled_before_start(id)),
        }
        let theirs = self.inner.nearby_tx.borrow().get(&to).filter(|n| !n.can_receive).map(|n| n.version.clone());
        if let Some(theirs) = theirs {
            self.inner.shared.end(&id);
            return Err(TransferError::Failed(update_needed(&dev.name, &theirs)).into());
        }
        let node = self.clone();
        let res = transfer::send(
            self.endpoint(),
            &self.inner.shared,
            move || node.addr_for(to),
            dev.name,
            selection,
            text,
            Some(id),
        )
        .await;
        // `send` normally removes the registration itself, but not when it
        // refused before starting ("nothing to send"…); a stale entry would
        // carry its cancel flag over to a retry with the same id.
        self.inner.shared.end(&id);
        res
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
        // The port is released once every copy of this node is dropped; a
        // node started next in this process waits a little for it.
        let port = self.local_addrs().first().map(|a| a.port());
        if let Some(p) = port {
            RELEASING.lock().unwrap().insert(p);
        }
        match tokio::time::timeout(Duration::from_secs(3), self.inner.router.shutdown()).await {
            Ok(Err(e)) => warn!("shutdown: {e:#}"),
            Err(_) => debug!("shutdown timed out; closing anyway"),
            Ok(Ok(())) => {}
        }
        // Outgoing sends still waiting (scanning, looking for the device,
        // between retries) hold copies of this node: stop them. This comes
        // after closing the connections, so receivers keep partial data.
        self.inner.shared.stop_sends();
        // Free the data folder for whoever runs next. Unlocked explicitly:
        // closing alone would keep it locked while a program this process
        // is starting still holds a copy of the file (between fork and exec).
        if let Some(f) = self.inner.lock.lock().unwrap().take() {
            let _ = f.unlock();
        }
    }

    // ── device discovery ──

    /// Should we talk to this (unauthenticated) device at all?
    fn may_contact(&self, id: &EndpointId) -> bool {
        if self.inner.store.is_paired(id) {
            return true;
        }
        if !self.config().advertise {
            return false; // hidden: never introduce ourselves to strangers
        }
        let nearby = self.inner.nearby_tx.borrow();
        nearby.contains_key(id)
            || nearby.keys().filter(|k| !self.inner.store.is_paired(k)).count() < MAX_UNPAIRED_NEARBY
    }

    /// Says hello to a device (proving who it is) and records it as nearby
    /// with the addresses that worked.
    async fn greet(&self, id: EndpointId, addrs: Vec<SocketAddr>, probed: bool, tag: Option<String>) -> bool {
        if !self.may_contact(&id) {
            return false;
        }
        let paired = self.inner.store.is_paired(&id);
        {
            let mut last = self.inner.last_greet.lock().unwrap();
            if last.get(&id).is_some_and(|t| t.elapsed() < REGREET_INTERVAL) {
                // Greeted moments ago: fine if nothing changed, otherwise
                // the caller queues a retry.
                return self.inner.nearby_tx.borrow().get(&id).is_some_and(|n| n.addrs == addrs && n.tag == tag);
            }
            let mut inflight = self.inner.hello_inflight.lock().unwrap();
            // Strangers can't queue unlimited hellos (spoofed mDNS floods).
            if (!paired && inflight.len() >= MAX_PENDING_GREETS) || !inflight.insert(id) {
                return false;
            }
            last.insert(id, Instant::now());
            if last.len() > 4096 {
                last.retain(|_, t| t.elapsed() < REGREET_INTERVAL);
            }
        }
        let res = {
            let Ok(_slot) = self.inner.greet_slots.acquire().await else {
                self.inner.hello_inflight.lock().unwrap().remove(&id);
                return false;
            };
            let addr = if addrs.is_empty() { EndpointAddr::from(id) } else { ip_addr(id, &addrs) };
            // A paired device may be on another network: finding it there
            // (address lookup, relay) takes longer.
            let wait = if paired && self.config().internet.is_on() { HELLO_TIMEOUT_INTERNET } else { HELLO_TIMEOUT };
            tokio::time::timeout(wait, hello::query(self.endpoint(), addr, &self.device_name())).await
        };
        self.inner.hello_inflight.lock().unwrap().remove(&id);
        match res {
            Ok(Ok((h, used, path))) => {
                debug!(%id, name = %h.name, probed, ?path, "device is reachable");
                self.inner.unanswered.lock().unwrap().remove(&id);
                self.inner.retry_at.lock().unwrap().remove(&id);
                if path.is_some_and(|p| p != PathKind::Relay) {
                    self.inner.shared.note_direct(id, true);
                }
                // Only the address the authenticated hello actually came from
                // is saved: announced ones can be spoofed, even next to the
                // real one.
                // Through a relay nothing direct was proven: keep what was saved.
                let proven = match (used, path) {
                    (Some(u), _) => vec![u],
                    (None, Some(PathKind::Relay)) => Vec::new(),
                    (None, _) => addrs.clone(),
                };
                if let Err(e) = self.inner.store.seen(&id, Some(&h.name), &proven) {
                    warn!("updating paired device: {e:#}");
                }
                self.inner.nearby_tx.send_if_modified(|m| {
                    let can_receive = h.can_receive();
                    let new = Nearby {
                        name: h.name,
                        os: h.os,
                        version: h.version,
                        can_receive,
                        addrs,
                        tag,
                        proven,
                        probed,
                        path,
                    };
                    if m.get(&id) == Some(&new) {
                        false
                    } else {
                        m.insert(id, new);
                        true
                    }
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

    /// Remembers a device that was announced but didn't answer, for a retry.
    fn queue_retry(&self, id: EndpointId, addrs: Vec<SocketAddr>) {
        let mut u = self.inner.unanswered.lock().unwrap();
        if u.len() < MAX_UNANSWERED || u.contains_key(&id) || self.inner.store.is_paired(&id) {
            u.insert(id, addrs);
        }
    }

    /// A device announced itself (or announced changes).
    fn on_discovered(&self, endpoint_info: &iroh::address_lookup::EndpointInfo) {
        let id = endpoint_info.endpoint_id;
        if id == self.id() || !self.may_contact(&id) {
            return;
        }
        let addrs = with_loopback(endpoint_info.ip_addrs().copied().collect(), &self.local_addrs());
        let tag = endpoint_info.data.user_data().map(|u| u.to_string());
        // New device, or a known one announcing new addresses (it
        // restarted) or a new tag (renamed, updated): say hello. Otherwise
        // nothing to do: mDNS itself shows it's still there. mDNS isn't
        // authenticated, so addresses and names are only trusted once a
        // hello succeeds.
        let known = self.inner.nearby_tx.borrow().get(&id).map(|n| (n.addrs.clone(), n.tag.clone()));
        if known.as_ref().is_some_and(|(a, t)| *a == addrs && *t == tag) {
            return;
        }
        let node = self.clone();
        tokio::spawn(async move {
            if !node.greet(id, addrs.clone(), false, tag).await {
                node.queue_retry(id, addrs);
            }
        });
    }

    /// Devices that left the network.
    fn gone(&self, ids: &[EndpointId]) {
        let mut u = self.inner.unanswered.lock().unwrap();
        for id in ids {
            u.remove(id);
        }
        drop(u);
        self.inner.nearby_tx.send_if_modified(|m| {
            let before = m.len();
            for id in ids {
                m.remove(id);
            }
            m.len() != before
        });
    }

    /// mDNS's "device left" notices can be lost: the library drops events
    /// when a burst fills its queue (20), e.g. many devices starting or
    /// stopping at once, and gone devices then stayed in Nearby until a
    /// restart. So every [`PRESENCE_EVERY`] ask mDNS's own address book
    /// about each device it showed us: one it no longer has is gone. (No
    /// network traffic: the address book is local.)
    async fn run_presence(self, mdns: MdnsAddressLookup) {
        use iroh::address_lookup::AddressLookup;
        loop {
            tokio::time::sleep(self.inner.shared.config.presence_every).await;
            let ids: Vec<EndpointId> =
                self.inner.nearby_tx.borrow().iter().filter(|(_, n)| !n.probed).map(|(id, _)| *id).collect();
            let mut checks = tokio::task::JoinSet::new();
            for id in ids {
                let Some(mut answers) = mdns.resolve(id) else { continue };
                checks.spawn(async move {
                    // Known: answered at once from the address book.
                    let answer = tokio::time::timeout(Duration::from_millis(500), answers.next()).await;
                    (id, answer.ok().flatten().and_then(Result::ok))
                });
            }
            let mut gone = Vec::new();
            while let Some(Ok((id, answer))) = checks.join_next().await {
                match answer {
                    // While we asked, its news came to us instead of the
                    // event stream: handle it the same way.
                    Some(item) => self.on_discovered(item.endpoint_info()),
                    None => gone.push(id),
                }
            }
            if !gone.is_empty() {
                info!(count = gone.len(), "devices no longer announced on the network");
                self.gone(&gone);
            }
        }
    }

    /// Tests: lists a device as seen by mDNS without it being there.
    #[doc(hidden)]
    pub fn pretend_nearby(&self, id: EndpointId, name: &str) {
        let n = Nearby {
            name: name.to_string(),
            os: "test".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            can_receive: true,
            addrs: Vec::new(),
            tag: None,
            proven: Vec::new(),
            probed: false,
            path: Some(PathKind::Lan),
        };
        self.inner.nearby_tx.send_modify(|m| {
            m.insert(id, n);
        });
    }

    async fn run_discovery(self, mdns: MdnsAddressLookup) {
        let mut events = mdns.subscribe().await;
        while let Some(event) = events.next().await {
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => self.on_discovered(&endpoint_info),
                DiscoveryEvent::Expired { endpoint_id } => {
                    debug!(%endpoint_id, "mDNS expired");
                    self.gone(&[endpoint_id]);
                }
                _ => {}
            }
        }
    }

    /// Re-checks devices that mDNS can't see or that didn't answer yet:
    /// paired devices at their saved addresses (mDNS blocked), and announced
    /// devices whose first hello failed (e.g. a firewall prompt was open).
    /// Updates how listed devices are reached.
    fn set_paths(&self, routes: &std::collections::HashMap<EndpointId, PathKind>) {
        self.inner.nearby_tx.send_if_modified(|m| {
            let mut changed = false;
            for (id, path) in routes {
                if let Some(n) = m.get_mut(id).filter(|n| n.path != Some(*path)) {
                    n.path = Some(*path);
                    changed = true;
                }
            }
            changed
        });
    }

    /// Tests: shows `id` as reached by `path` until something corrects it.
    #[doc(hidden)]
    pub fn pretend_path(&self, id: EndpointId, path: PathKind) {
        self.set_paths(&[(id, path)].into());
    }

    async fn run_probe(self) {
        let mut round = 0u32;
        loop {
            let knocked = tokio::select! {
                _ = tokio::time::sleep(PROBE_INTERVAL) => false,
                _ = self.inner.shared.knocked.notified() => true,
            };
            if knocked {
                self.greet_knocks().await;
                continue;
            }
            round = round.wrapping_add(1);
            let recheck = round.is_multiple_of(RECHECK_EVERY);
            let nearby = self.inner.nearby_tx.borrow().clone();
            // Forgotten devices found by probing drop out.
            self.inner.nearby_tx.send_if_modified(|m| {
                let before = m.len();
                m.retain(|id, n| !n.probed || self.inner.store.is_paired(id));
                m.len() != before
            });
            let mut checks = tokio::task::JoinSet::new();
            let gateways = gateways();
            for dev in self.inner.store.list() {
                let node = self.clone();
                match nearby.get(&dev.id) {
                    // mDNS shows it's there, and it says hello again when
                    // its name or addresses change: nothing to do.
                    // (Except how it's reached, when that was over a relay.)
                    Some(n)
                        if !n.probed
                            && n.path != Some(PathKind::Lan)
                            && !self.inner.shared.in_transfer_with(&dev.id) =>
                    {
                        let (addrs, tag) = (n.addrs.clone(), n.tag.clone());
                        checks.spawn(async move {
                            node.greet(dev.id, addrs, false, tag).await;
                        });
                    }
                    Some(n) if !n.probed => {}
                    // Found by probing (mDNS blocked): still there?
                    // (A running transfer shows that better, and a hello may
                    // not get through next to it.)
                    Some(_) if self.inner.shared.in_transfer_with(&dev.id) => {}
                    // Through a relay: look for a direct path every round.
                    Some(n) if !recheck && n.path == Some(PathKind::Relay) => {
                        checks.spawn(async move {
                            node.greet(dev.id, dev.last_addrs.clone(), true, None).await;
                        });
                    }
                    Some(_) if recheck => {
                        checks.spawn(async move {
                            if !node.greet(dev.id, dev.last_addrs.clone(), true, None).await {
                                node.inner.nearby_tx.send_if_modified(|m| m.remove(&dev.id).is_some());
                            }
                        });
                    }
                    Some(_) => {}
                    // Not seen: try where it was last (or let iroh look it
                    // up), less and less often while it doesn't answer.
                    None if self.retry_due(&dev.id) => {
                        let addrs = with_gateway_guesses(&dev.last_addrs, &gateways);
                        checks.spawn(async move {
                            let ok = node.greet(dev.id, addrs, true, None).await;
                            node.note_try(dev.id, ok);
                        });
                    }
                    None => {}
                }
            }
            // Announced devices whose hello failed (e.g. a firewall prompt
            // was open): retried with growing gaps as well.
            let retry: Vec<(EndpointId, Vec<SocketAddr>)> = self
                .inner
                .unanswered
                .lock()
                .unwrap()
                .iter()
                .filter(|(id, _)| self.retry_due(id))
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            for (id, addrs) in retry {
                let node = self.clone();
                checks.spawn(async move {
                    let ok = node.greet(id, addrs, false, None).await;
                    node.note_try(id, ok);
                });
            }
            while checks.join_next().await.is_some() {}
        }
    }

    /// Greets back paired devices that said hello to us but that we don't
    /// see yet, at the address their hello came from.
    async fn greet_knocks(&self) {
        let knocks: Vec<_> = self.inner.shared.knocks.lock().unwrap().drain().collect();
        let nearby = self.inner.nearby_tx.borrow().clone();
        let mut checks = tokio::task::JoinSet::new();
        for (id, from) in knocks {
            if nearby.contains_key(&id) {
                continue;
            }
            let Some(dev) = self.inner.store.list().into_iter().find(|d| d.id == id) else { continue };
            // New news: don't wait out the pause after an earlier try.
            self.inner.last_greet.lock().unwrap().remove(&id);
            let mut addrs = vec![from];
            addrs.extend(dev.last_addrs.iter().copied().filter(|a| *a != from));
            let node = self.clone();
            checks.spawn(async move {
                let ok = node.greet(id, addrs, true, None).await;
                node.note_try(id, ok);
            });
        }
        while checks.join_next().await.is_some() {}
    }

    /// Whether a device that didn't answer is due for another try.
    fn retry_due(&self, id: &EndpointId) -> bool {
        self.inner.retry_at.lock().unwrap().get(id).is_none_or(|(at, _)| Instant::now() >= *at)
    }

    /// Records a try: success clears the backoff, failure doubles the gap
    /// (15 s, 30 s, 1 min, then every 2 min).
    fn note_try(&self, id: EndpointId, ok: bool) {
        let mut retry = self.inner.retry_at.lock().unwrap();
        if ok {
            retry.remove(&id);
            return;
        }
        let gap = retry.get(&id).map_or(PROBE_INTERVAL, |(_, g)| (*g * 2).min(MAX_RETRY_GAP));
        // Just under the gap, so the probe round that falls due catches it.
        retry.insert(id, (Instant::now() + gap.saturating_sub(Duration::from_secs(1)), gap));
        if retry.len() > MAX_UNANSWERED * 2 {
            retry.retain(|_, (at, _)| Instant::now() < *at);
        }
    }

    /// Hourly: clear out stale partial downloads.
    async fn run_housekeeping(self) {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            let dir = self.download_dir();
            let in_use = self.inner.shared.active_partials();
            let _ = tokio::task::spawn_blocking(move || transfer::cleanup_stale_partials(&dir, &in_use)).await;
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
                _ = self.inner.shared.routes_changed.notified() => {
                    // A transfer knows best how a device is reached now.
                    let routes = std::mem::take(&mut *self.inner.shared.routes.lock().unwrap());
                    self.set_paths(&routes);
                    continue;
                }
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
                    auto_accept: p.auto_accept,
                    online: n.is_some(),
                    compatible: n.is_none_or(|n| n.can_receive),
                    path: n.and_then(|n| n.path),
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
                auto_accept: false,
                online: true,
                compatible: n.can_receive,
                path: n.path,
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
    shared: Arc<Shared>,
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
        // Tracked first, so forgetting the device right after the check
        // still closes this connection.
        let _tracked = self.shared.track(&conn);
        if !self.store.is_paired(&conn.remote_id()) {
            debug!(peer = %conn.remote_id(), "rejected: not paired");
            conn.close(close::NOT_PAIRED.into(), b"not paired");
            return Err(AcceptError::NotAllowed { meta: Default::default() });
        }
        self.inner.accept(conn).await
    }
}

/// Internet address lookup: publishes this device's home relay (signed with
/// its key, under its device ID) to n0's DNS server, and looks up paired
/// devices there. Direct IP addresses and the info tag are left out of what
/// is published; paired devices learn direct addresses from the connection
/// itself.
fn add_internet_lookup(endpoint: &Endpoint, lookup: &iroh::address_lookup::AddressLookupServices) {
    use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};
    let tls = endpoint.tls_config().clone();
    let mut publisher = PkarrPublisher::n0_dns();
    let mut resolver = PkarrResolver::n0_dns();
    if let Ok(dns) = endpoint.dns_resolver() {
        publisher = publisher.dns_resolver(dns.clone());
        resolver = resolver.dns_resolver(dns.clone());
        lookup.add(DnsAddressLookup::n0_dns().dns_resolver(dns.clone()).build());
    }
    lookup.add(PublishWithoutTag(publisher.build(endpoint.secret_key().clone(), tls.clone())));
    lookup.add(resolver.build(tls));
}

/// Publishes through `0` without the user data (the info tag: a hash of
/// the device name, version and protocols). mDNS still announces it on the
/// local network, where it is needed.
#[derive(Debug)]
struct PublishWithoutTag<T>(T);

impl<T: iroh::address_lookup::AddressLookup> iroh::address_lookup::AddressLookup for PublishWithoutTag<T> {
    fn publish(&self, data: &iroh::address_lookup::EndpointData) {
        let mut data = data.clone();
        data.set_user_data(None);
        data.clear_ip_addrs();
        self.0.publish(&data);
    }
}

fn ip_addr(id: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(id, addrs.iter().copied().map(TransportAddr::Ip))
}

/// If a peer advertises only *our own* IPs, it runs on this machine (two
/// copies for testing): talk to it over loopback only. Traffic to our own
/// Wi-Fi/Ethernet address can be filtered or slowed by the OS (macOS's Local
/// Network privacy drops it for some apps), while loopback always works.
/// Another machine can share *some* address with us (Docker or VM network
/// adapters use the same IPs everywhere), so one match isn't enough.
fn with_loopback(addrs: Vec<SocketAddr>, local: &[SocketAddr]) -> Vec<SocketAddr> {
    let mine: HashSet<std::net::IpAddr> = local.iter().map(|a| a.ip()).collect();
    let is_mine = |a: &SocketAddr| mine.contains(&a.ip()) || a.ip().is_loopback();
    if addrs.is_empty() || !addrs.iter().all(is_mine) {
        return addrs;
    }
    let mut loopback: Vec<SocketAddr> = Vec::new();
    for a in &addrs {
        let l = match a {
            SocketAddr::V4(v4) => SocketAddr::from(([127, 0, 0, 1], v4.port())),
            SocketAddr::V6(v6) => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port())),
        };
        if !loopback.contains(&l) {
            loopback.push(l);
        }
    }
    if loopback.is_empty() {
        addrs
    } else {
        loopback
    }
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

/// A short tag of what a device's hello would say (name, version,
/// protocols), published in its mDNS announcement. Other devices say hello
/// again only when it changes, instead of every minute.
fn info_tag(name: &str, protocols: &[String]) -> iroh::address_lookup::UserData {
    let mut h = blake3::Hasher::new();
    for part in [hello::clean_name(name).as_str(), env!("CARGO_PKG_VERSION")]
        .into_iter()
        .chain(protocols.iter().map(String::as_str))
    {
        h.update(part.as_bytes());
        h.update(&[0]);
    }
    let hex: String = h.finalize().as_bytes()[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("s={hex}").parse().expect("a short ASCII tag is valid user data")
}

/// What to tell the user when `name`, running Sharere `theirs`, can't
/// receive from this device: whichever side is older needs the update.
pub fn update_needed(name: &str, theirs: &str) -> String {
    let ours = env!("CARGO_PKG_VERSION");
    match (parse_version(theirs), parse_version(ours)) {
        (Some(t), Some(o)) if t < o => format!(
            "{name} has an older Sharere ({theirs}) that can't receive from this one ({ours}). Update Sharere on {name}."
        ),
        (Some(t), Some(o)) if t > o => format!(
            "{name} has a newer Sharere ({theirs}) that this one ({ours}) can't send to. Update Sharere on this device."
        ),
        _ => format!(
            "{name} runs Sharere {theirs}, which can't receive from this version ({ours}). Update Sharere on both devices."
        ),
    }
}

/// `major.minor.patch` of a version string (pre-release and build parts ignored).
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// The gateways of this computer's networks (private IPv4 only). When a
/// laptop shares its own hotspot it is the gateway there, so a paired
/// device that can't be found is also tried at each gateway, on its usual
/// port. Safe to guess: a connection only counts if the device proves its
/// key.
fn gateways() -> Vec<std::net::Ipv4Addr> {
    let mut out: Vec<std::net::Ipv4Addr> = netdev::get_interfaces()
        .into_iter()
        .filter_map(|i| i.gateway)
        .flat_map(|g| g.ipv4)
        .filter(|ip| ip.is_private())
        .collect();
    out.sort();
    out.dedup();
    out.truncate(4);
    out
}

/// `known` plus each gateway at the ports `known` uses.
fn with_gateway_guesses(known: &[SocketAddr], gateways: &[std::net::Ipv4Addr]) -> Vec<SocketAddr> {
    let mut out = known.to_vec();
    let ports: BTreeSet<u16> = known.iter().map(|a| a.port()).collect();
    for g in gateways {
        for p in &ports {
            let a = SocketAddr::from((*g, *p));
            if !out.contains(&a) {
                out.push(a);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// Random loss of a share p of the packets leaves about p(1-p) pieces per
    /// packet, a quarter at worst; packets carry at least about 1150 bytes.
    #[test]
    fn loss_cannot_leave_more_pieces_than_the_quic_library_allows() {
        let packets = STREAM_WINDOW / 1150;
        assert!(packets / 4 < 1024 * 9 / 10, "{} pieces", packets / 4);
    }

    /// The tag changes exactly when what the hello says changes.
    #[test]
    fn info_tag_follows_name_and_protocols() {
        let p = hello::supported_protocols();
        let tag = |name: &str, p: &[String]| info_tag(name, p).to_string();
        assert_eq!(tag("Work PC", &p), tag("Work PC", &p));
        assert_eq!(tag("Work PC", &p), tag("  Work PC ", &p), "the same name once cleaned");
        assert_ne!(tag("Work PC", &p), tag("Home PC", &p));
        assert_ne!(tag("Work PC", &p), tag("Work PC", &p[..1]));
        assert!(tag("Work PC", &p).len() < 32, "small enough for every announcement");
    }

    /// A silent device is tried less and less often, and normally again
    /// once it answers.
    #[tokio::test]
    async fn silent_devices_are_retried_with_growing_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = NodeConfig::new(dir.path().to_path_buf());
        c.download_dir = dir.path().join("dl");
        let node = Node::start(c).await.unwrap();
        let id = SecretKey::generate().public();
        let gap = |n: &Node| n.inner.retry_at.lock().unwrap().get(&id).map(|(_, g)| g.as_secs());
        assert!(node.retry_due(&id), "never tried: due");
        let mut seen = vec![];
        for _ in 0..5 {
            node.note_try(id, false);
            seen.push(gap(&node).unwrap());
        }
        assert_eq!(seen, [15, 30, 60, 120, 120]);
        assert!(!node.retry_due(&id), "just failed: not due yet");
        node.note_try(id, true);
        assert_eq!(gap(&node), None);
        assert!(node.retry_due(&id));
        node.shutdown().await;
    }

    #[test]
    fn update_message_names_the_older_side() {
        let older = update_needed("Acer", "0.0.1");
        assert!(older.contains("Update Sharere on Acer"), "{older}");
        let newer = update_needed("Acer", "99.0.0");
        assert!(newer.contains("Update Sharere on this device"), "{newer}");
        let odd = update_needed("Acer", "Unnamed device");
        assert!(odd.contains("on both devices"), "{odd}");
        assert_eq!(parse_version("1.2.3-beta.1+abc"), Some((1, 2, 3)));
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
    }

    use super::*;

    #[test]
    fn loopback_added_only_for_own_ips() {
        let local: Vec<SocketAddr> = vec!["192.168.1.5:1111".parse().unwrap(), "172.17.0.1:1111".parse().unwrap()];
        let same = with_loopback(vec!["192.168.1.5:2222".parse().unwrap(), "172.17.0.1:2222".parse().unwrap()], &local);
        assert_eq!(same, vec!["127.0.0.1:2222".parse::<SocketAddr>().unwrap()]);
        let other = with_loopback(vec!["192.168.1.9:2222".parse().unwrap()], &local);
        assert_eq!(other.len(), 1);
        // Regression (review 2): another machine with Docker shares the
        // 172.17.0.1 bridge address; its real addresses must be kept.
        let docker: Vec<SocketAddr> = vec!["192.168.1.9:2222".parse().unwrap(), "172.17.0.1:2222".parse().unwrap()];
        assert_eq!(with_loopback(docker.clone(), &local), docker);
    }

    #[test]
    fn parse_id_roundtrip() {
        let id = [0xab; 16];
        assert_eq!(parse_id(&crate::proto::hex(&id)), Some(id));
        assert_eq!(parse_id("zz"), None);
        assert_eq!(parse_id(&"g".repeat(32)), None);
    }

    #[test]
    fn port_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let p = persistent_port(dir.path());
        assert!(p >= 20000);
        assert_eq!(persistent_port(dir.path()), p);
    }

    #[tokio::test]
    async fn second_node_on_same_data_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = NodeConfig::new(dir.path().to_path_buf());
        c.download_dir = dir.path().join("dl");
        let a = Node::start(c.clone()).await.unwrap();
        let err = Node::start(c.clone()).await.err().expect("second node must be refused");
        assert!(format!("{err:#}").contains("already running"), "{err:#}");
        a.shutdown().await;
        Node::start(c).await.expect("free again after the first one stops").shutdown().await;
    }

    #[test]
    fn gateways_are_tried_at_the_devices_port() {
        let known: Vec<SocketAddr> = vec!["192.168.29.251:29510".parse().unwrap()];
        let gw = ["192.168.137.1".parse().unwrap(), "192.168.29.251".parse().unwrap()];
        let all = with_gateway_guesses(&known, &gw);
        let want: Vec<SocketAddr> =
            vec!["192.168.29.251:29510".parse().unwrap(), "192.168.137.1:29510".parse().unwrap()];
        assert_eq!(all, want);
        assert!(with_gateway_guesses(&[], &gw).is_empty(), "no known port: nothing to guess");
    }
}
