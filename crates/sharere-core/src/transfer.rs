//! File and text transfer (`sharere/send/1`). See [`crate::proto`] for the
//! message flow.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use iroh::{
    endpoint::{Connection, ConnectionError, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr, EndpointId,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter},
    task::JoinSet,
};
use tracing::{debug, warn};

use crate::{
    events::{Direction, Event, TransferInfo},
    hello::clean_name,
    node::AcceptMode,
    proto::{
        close, hex, Done, Entry, EntryKind, FileHeader, Offer, Outcome, Reply, TransferId, ALPN, DATA_STREAMS,
        MAX_ENTRIES, MAX_TEXT,
    },
    sanitize,
    shared::Shared,
    wire,
};

const CHUNK: usize = 1024 * 1024;
/// Name of the hidden folder (inside the download folder) holding
/// in-progress files.
pub const PARTIAL_DIR: &str = ".partial";
/// Keep this much disk space free after a transfer.
const DISK_MARGIN: u64 = 64 * 1024 * 1024;
const SEND_ATTEMPTS: u32 = 3;

/// Errors that end a transfer for good (no automatic retry).
#[derive(Debug)]
pub enum TransferError {
    Declined(String),
    Cancelled,
    Failed(String),
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransferError::Declined(r) => write!(f, "declined: {r}"),
            TransferError::Cancelled => write!(f, "cancelled"),
            TransferError::Failed(r) => write!(f, "{r}"),
        }
    }
}
impl std::error::Error for TransferError {}

fn failed(msg: impl Into<String>) -> anyhow::Error {
    TransferError::Failed(msg.into()).into()
}

// ───────────────────────── collecting local files ─────────────────────────

/// Files and folders selected for sending.
#[derive(Debug, Clone)]
pub struct Selection {
    pub entries: Vec<Entry>,
    /// Source path for each entry (`None` for folders).
    pub sources: Vec<Option<PathBuf>>,
    /// Symlinks and special files that were skipped.
    pub skipped: Vec<PathBuf>,
}

impl Selection {
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(Entry::size).sum()
    }
    pub fn file_count(&self) -> u64 {
        self.entries.iter().filter(|e| !e.is_dir()).count() as u64
    }
}

/// Builds the entry list for `paths` (files and/or folders, recursively).
/// Symlinks inside folders are skipped, never followed.
pub fn collect(paths: &[PathBuf]) -> Result<Selection> {
    let mut sel = Selection { entries: Vec::new(), sources: Vec::new(), skipped: Vec::new() };
    for p in paths {
        let meta = std::fs::metadata(p).with_context(|| format!("can't open {}", p.display()))?;
        let canonical = p.canonicalize().with_context(|| format!("can't open {}", p.display()))?;
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("{} has no usable name", p.display()))?
            .to_string();
        if meta.is_file() {
            sel.entries.push(entry(name, &meta));
            sel.sources.push(Some(canonical));
        } else if meta.is_dir() {
            sel.entries.push(entry(name.clone(), &meta));
            sel.sources.push(None);
            let walker = walkdir::WalkDir::new(&canonical).min_depth(1).follow_links(false).sort_by_file_name();
            for item in walker {
                let item = item.with_context(|| format!("reading folder {}", p.display()))?;
                let ft = item.file_type();
                if !(ft.is_dir() || ft.is_file()) {
                    sel.skipped.push(item.path().to_path_buf());
                    continue;
                }
                let rel = item.path().strip_prefix(&canonical)?;
                let mut path = name.clone();
                for comp in rel.components() {
                    let c = comp
                        .as_os_str()
                        .to_str()
                        .ok_or_else(|| anyhow!("{} has a name that isn't valid text", item.path().display()))?;
                    path.push('/');
                    path.push_str(c);
                }
                let meta = item.metadata()?;
                sel.entries.push(entry(path, &meta));
                sel.sources.push(ft.is_file().then(|| item.path().to_path_buf()));
            }
        } else {
            bail!("{} is not a file or folder", p.display());
        }
    }
    sanitize::check_entries(sel.entries.iter().map(|e| (e.path.as_str(), e.is_dir())))
        .map_err(|e| anyhow!("can't send this selection: {e}"))?;
    if sel.entries.len() > MAX_ENTRIES {
        bail!("too many files ({}; the limit is {MAX_ENTRIES})", sel.entries.len());
    }
    Ok(sel)
}

fn entry(path: String, meta: &std::fs::Metadata) -> Entry {
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    let kind = if meta.is_dir() { EntryKind::Dir } else { EntryKind::File { size: meta.len() } };
    Entry { path, kind, mtime, executable }
}

fn top_names(entries: &[Entry]) -> Vec<String> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter_map(|e| e.path.split('/').next())
        .filter(|t| seen.insert(t.to_string()))
        .take(5)
        .map(str::to_string)
        .collect()
}

/// Did the peer close the connection with this application code?
fn closed_with(conn: &Connection, code: u32) -> bool {
    matches!(
        conn.close_reason(),
        Some(ConnectionError::ApplicationClosed(ac)) if ac.error_code == code.into()
    )
}

fn peer_cancelled(conn: &Connection) -> bool {
    closed_with(conn, close::CANCELLED)
}

fn spawn_progress(shared: Arc<Shared>, id: String, done: Arc<AtomicU64>, total: u64) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = u64::MAX;
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = done.load(Ordering::Relaxed);
            if now != last {
                last = now;
                shared.emit(Event::Progress { id: id.clone(), done: now, total });
            }
        }
    })
}

// ───────────────────────────── sending ─────────────────────────────

/// Sends `selection` and/or `text` to `addr`. Runs until the transfer
/// finishes; progress is reported through events. Retries automatically
/// (resuming) if the connection drops.
pub async fn send(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    addr: EndpointAddr,
    peer_name: String,
    selection: Selection,
    text: Option<String>,
    resume_id: Option<TransferId>,
) -> Result<TransferId> {
    if let Some(t) = &text {
        if t.len() > MAX_TEXT {
            bail!("text is too long ({} bytes; the limit is {MAX_TEXT})", t.len());
        }
    }
    if selection.entries.is_empty() && text.is_none() {
        bail!("nothing to send");
    }
    let id: TransferId = resume_id.unwrap_or_else(rand::random);
    let idhex = hex(&id);
    let total = selection.total_bytes();
    let info = TransferInfo {
        id: idhex.clone(),
        direction: Direction::Send,
        peer: addr.id,
        peer_name,
        files: selection.file_count(),
        total_bytes: total,
        names: top_names(&selection.entries),
        has_text: text.is_some(),
    };
    let offer = Offer {
        transfer_id: id,
        sender_name: shared.config.device_name.clone(),
        entries: selection.entries.clone(),
        text,
    };
    shared.emit(Event::Started { transfer: info });
    let progress = Arc::new(AtomicU64::new(0));
    let ticker = spawn_progress(shared.clone(), idhex.clone(), progress.clone(), total);
    let sources = Arc::new(selection.sources);

    let mut attempt = 0;
    let result = loop {
        attempt += 1;
        let r = send_once(endpoint, shared, &addr, &offer, &sources, &progress, attempt).await;
        match r {
            Ok(()) => break Ok(()),
            Err(_) if shared.was_cancelled(&id) => break Err(TransferError::Cancelled.into()),
            Err(e) if e.downcast_ref::<TransferError>().is_some() || attempt >= SEND_ATTEMPTS => break Err(e),
            Err(e) => {
                warn!(id = %idhex, attempt, "send interrupted, retrying: {e:#}");
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
        }
    };
    ticker.abort();
    shared.unregister(&id);
    match &result {
        Ok(()) => {
            shared.emit(Event::Progress { id: idhex.clone(), done: total, total });
            shared.emit(Event::Completed { id: idhex, saved_to: vec![] });
        }
        Err(e) => match e.downcast_ref::<TransferError>() {
            Some(TransferError::Declined(r)) => shared.emit(Event::Declined { id: idhex, reason: r.clone() }),
            Some(TransferError::Cancelled) => shared.emit(Event::Cancelled { id: idhex }),
            _ => shared.emit(Event::Failed { id: idhex, error: format!("{e:#}") }),
        },
    }
    result.map(|()| id)
}

async fn send_once(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    addr: &EndpointAddr,
    offer: &Offer,
    sources: &Arc<Vec<Option<PathBuf>>>,
    progress: &Arc<AtomicU64>,
    attempt: u32,
) -> Result<()> {
    let id = offer.transfer_id;
    let conn = match wire::connect(endpoint, addr.clone(), ALPN).await {
        Ok(c) => c,
        // Unreachable on the first try: the device is off or elsewhere —
        // say so right away rather than retrying.
        Err(_) if attempt == 1 => return Err(failed(wire::UNREACHABLE)),
        Err(e) => return Err(e),
    };
    if conn.remote_id() != addr.id {
        bail!("connected to the wrong device");
    }
    shared.register(id, conn.clone());
    let res = send_on(&conn, offer, sources, progress).await;
    match &res {
        Ok(()) => conn.close(close::OK.into(), b"done"),
        Err(_) if peer_cancelled(&conn) => return Err(TransferError::Cancelled.into()),
        Err(_) if closed_with(&conn, close::NOT_PAIRED) => {
            return Err(failed("the other device doesn't recognise this one any more — pair them again"))
        }
        Err(_) if shared.was_cancelled(&id) => {}
        Err(e) if e.downcast_ref::<TransferError>().is_some() => conn.close(close::ERROR.into(), b"error"),
        Err(_) => {}
    }
    res
}

async fn send_on(
    conn: &Connection,
    offer: &Offer,
    sources: &Arc<Vec<Option<PathBuf>>>,
    progress: &Arc<AtomicU64>,
) -> Result<()> {
    let (mut ctl_s, mut ctl_r) = conn.open_bi().await?;
    wire::write_frame(&mut ctl_s, offer).await?;
    let reply: Reply = wire::expect_frame(&mut ctl_r).await?;
    let offsets = match reply {
        Reply::Decline { reason } => return Err(TransferError::Declined(reason).into()),
        Reply::Accept { offsets } => offsets,
    };
    let entries = Arc::new(offer.entries.clone());
    if offsets.len() != entries.len() || offsets.iter().zip(entries.iter()).any(|(o, e)| *o > e.size()) {
        return Err(failed("the other device sent an invalid reply"));
    }
    progress.store(offsets.iter().sum(), Ordering::Relaxed);
    let offsets = Arc::new(offsets);

    let files: VecDeque<usize> = (0..entries.len()).filter(|&i| !entries[i].is_dir()).collect();
    let workers = DATA_STREAMS.min(files.len());
    let queue = Arc::new(Mutex::new(files));
    let hashes = Arc::new(Mutex::new(vec![None; entries.len()]));
    let mut set = JoinSet::new();
    for _ in 0..workers {
        set.spawn(send_worker(
            conn.clone(),
            queue.clone(),
            hashes.clone(),
            entries.clone(),
            sources.clone(),
            offsets.clone(),
            progress.clone(),
        ));
    }
    while let Some(r) = set.join_next().await {
        r.context("send worker panicked")??;
    }
    let hashes = std::mem::take(&mut *hashes.lock().unwrap());
    wire::write_frame(&mut ctl_s, &Done { hashes }).await?;
    ctl_s.finish()?;
    match wire::expect_frame::<Outcome>(&mut ctl_r).await? {
        Outcome::Ok => Ok(()),
        Outcome::Failed { reason } => Err(failed(format!("the other device reported: {reason}"))),
    }
}

async fn send_worker(
    conn: Connection,
    queue: Arc<Mutex<VecDeque<usize>>>,
    hashes: Arc<Mutex<Vec<Option<[u8; 32]>>>>,
    entries: Arc<Vec<Entry>>,
    sources: Arc<Vec<Option<PathBuf>>>,
    offsets: Arc<Vec<u64>>,
    progress: Arc<AtomicU64>,
) -> Result<()> {
    let mut stream: Option<SendStream> = None;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let Some(i) = queue.lock().unwrap().pop_front() else { break };
        if stream.is_none() {
            stream = Some(conn.open_uni().await?);
        }
        let s = stream.as_mut().expect("just opened");
        let size = entries[i].size();
        let offset = offsets[i];
        let len = size - offset;
        let path = sources[i].as_ref().expect("files always have a source");
        let mut f =
            tokio::fs::File::open(path).await.map_err(|e| failed(format!("can't read {}: {e}", path.display())))?;
        let mut hasher = blake3::Hasher::new();
        let changed = || failed(format!("{} changed while it was being sent", path.display()));
        // Hash the part the receiver already has.
        let mut left = offset;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let n = f.read(&mut buf[..want]).await.map_err(|e| failed(format!("reading {}: {e}", path.display())))?;
            if n == 0 {
                return Err(changed());
            }
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        wire::write_frame(s, &FileHeader { index: i as u32, offset, len }).await?;
        let mut left = len;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let n = f.read(&mut buf[..want]).await.map_err(|e| failed(format!("reading {}: {e}", path.display())))?;
            if n == 0 {
                return Err(changed());
            }
            hasher.update(&buf[..n]);
            s.write_all(&buf[..n]).await?;
            progress.fetch_add(n as u64, Ordering::Relaxed);
            left -= n as u64;
        }
        hashes.lock().unwrap()[i] = Some(*hasher.finalize().as_bytes());
    }
    if let Some(mut s) = stream {
        s.finish()?;
    }
    Ok(())
}

// ──────────────────────────── receiving ────────────────────────────

#[derive(Clone)]
pub struct ReceiveHandler {
    shared: Arc<Shared>,
}

impl ReceiveHandler {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
}

impl fmt::Debug for ReceiveHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReceiveHandler")
    }
}

impl ProtocolHandler for ReceiveHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Err(e) = receive(&self.shared, conn).await {
            debug!("receive ended: {e:#}");
        }
        Ok(())
    }
}

/// Checks an incoming offer; returns (total bytes, file count).
pub fn validate_offer(o: &Offer) -> Result<(u64, u64)> {
    if o.entries.len() > MAX_ENTRIES {
        bail!("too many files");
    }
    if o.text.as_ref().is_some_and(|t| t.len() > MAX_TEXT) {
        bail!("text too long");
    }
    if o.entries.is_empty() && o.text.is_none() {
        bail!("empty offer");
    }
    sanitize::check_entries(o.entries.iter().map(|e| (e.path.as_str(), e.is_dir())))?;
    let mut total: u64 = 0;
    for e in &o.entries {
        total = total.checked_add(e.size()).ok_or_else(|| anyhow!("sizes overflow"))?;
    }
    let files = o.entries.iter().filter(|e| !e.is_dir()).count() as u64;
    Ok((total, files))
}

async fn decline(ctl_s: &mut SendStream, reason: &str) {
    let _ = wire::write_frame(ctl_s, &Reply::Decline { reason: reason.to_string() }).await;
    let _ = ctl_s.finish();
}

async fn receive(shared: &Arc<Shared>, conn: Connection) -> Result<()> {
    let peer = conn.remote_id();
    let (mut ctl_s, mut ctl_r) = conn.accept_bi().await?;
    let offer: Offer = wire::expect_frame(&mut ctl_r).await?;
    let id = offer.transfer_id;
    let idhex = hex(&id);
    let sender_name = clean_name(&offer.sender_name);
    let (total, files) = match validate_offer(&offer) {
        Ok(v) => v,
        Err(e) => {
            decline(&mut ctl_s, &format!("invalid offer: {e}")).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            return Err(e);
        }
    };
    let info = TransferInfo {
        id: idhex.clone(),
        direction: Direction::Receive,
        peer,
        peer_name: sender_name.clone(),
        files,
        total_bytes: total,
        names: top_names(&offer.entries),
        has_text: offer.text.is_some(),
    };

    let accept = match shared.config.accept_mode {
        AcceptMode::Auto => true,
        AcceptMode::Ask => shared.ask(id, info.clone()).await,
    };
    if !accept {
        decline(&mut ctl_s, "the other device declined").await;
        shared.emit(Event::Declined { id: idhex, reason: "declined".into() });
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        return Ok(());
    }

    // A retry of the same transfer replaces any older connection for it,
    // and waits until the old handler has stopped writing.
    let lock = shared.transfer_lock(peer, id, &conn);
    let _guard = lock.lock().await;
    shared.register(id, conn.clone());
    let progress = Arc::new(AtomicU64::new(0));
    let ticker = spawn_progress(shared.clone(), idhex.clone(), progress.clone(), total);
    let res = receive_accepted(shared, &conn, peer, &sender_name, offer, info, ctl_s, ctl_r, &progress).await;
    ticker.abort();
    let cancelled = shared.was_cancelled(&id) || peer_cancelled(&conn);
    shared.unregister(&id);
    match &res {
        Ok(saved) => {
            shared.emit(Event::Progress { id: idhex.clone(), done: total, total });
            shared.emit(Event::Completed { id: idhex, saved_to: saved.clone() });
        }
        Err(_) if cancelled => shared.emit(Event::Cancelled { id: idhex }),
        Err(e) => shared.emit(Event::Failed { id: idhex, error: format!("{e:#}") }),
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    res.map(|_| ())
}

struct RecvState {
    entries: Vec<Entry>,
    offsets: Vec<u64>,
    pdir: PathBuf,
    claimed: Mutex<Vec<bool>>,
    hashes: Mutex<Vec<Option<[u8; 32]>>>,
    progress: Arc<AtomicU64>,
}

#[allow(clippy::too_many_arguments)]
async fn receive_accepted(
    shared: &Arc<Shared>,
    conn: &Connection,
    peer: EndpointId,
    sender_name: &str,
    offer: Offer,
    info: TransferInfo,
    mut ctl_s: SendStream,
    ctl_r: RecvStream,
    progress: &Arc<AtomicU64>,
) -> Result<Vec<PathBuf>> {
    let id = offer.transfer_id;
    let idhex = hex(&id);
    let root = shared.config.download_dir.clone();
    let has_files = !offer.entries.is_empty();

    let offsets = if has_files {
        tokio::fs::create_dir_all(&root).await.with_context(|| format!("creating {}", root.display()))?;
        let pdir = partial_dir(&root, &peer, &id);
        let offsets = prepare_partial(&pdir, &offer.entries).await?;
        let needed: u64 = offer.entries.iter().zip(&offsets).map(|(e, o)| e.size() - o).sum();
        let avail = fs4::available_space(&root).unwrap_or(u64::MAX);
        if needed.saturating_add(DISK_MARGIN) > avail {
            let msg = format!("not enough disk space (needs {} MB, {} MB free)", needed / 1_000_000, avail / 1_000_000);
            decline(&mut ctl_s, &msg).await;
            return Err(failed(msg));
        }
        offsets
    } else {
        Vec::new()
    };
    progress.store(offsets.iter().sum(), Ordering::Relaxed);
    wire::write_frame(&mut ctl_s, &Reply::Accept { offsets: offsets.clone() }).await?;
    shared.emit(Event::Started { transfer: info });

    let n = offer.entries.len();
    let files_total = offer.entries.iter().filter(|e| !e.is_dir()).count();
    let state = Arc::new(RecvState {
        pdir: partial_dir(&root, &peer, &id),
        entries: offer.entries,
        offsets,
        claimed: Mutex::new(vec![false; n]),
        hashes: Mutex::new(vec![None; n]),
        progress: progress.clone(),
    });

    let mut ctl_r = ctl_r;
    let mut ctl_task = Some(tokio::spawn(async move { wire::expect_frame::<Done>(&mut ctl_r).await }));
    let mut done: Option<Done> = None;
    let mut completed = 0usize;
    let mut set = JoinSet::new();
    while done.is_none() || completed < files_total {
        tokio::select! {
            uni = conn.accept_uni() => {
                set.spawn(recv_stream(state.clone(), uni?));
            }
            Some(r) = set.join_next() => {
                completed += r.context("receive worker panicked")??;
            }
            d = async { ctl_task.as_mut().expect("guarded").await }, if ctl_task.is_some() => {
                ctl_task = None;
                done = Some(d.context("control task panicked")??);
            }
        }
    }
    let done = done.expect("loop exits only when done is set");

    // Verify every file's hash.
    if done.hashes.len() != n {
        let reason = "invalid completion message".to_string();
        let _ = wire::write_frame(&mut ctl_s, &Outcome::Failed { reason: reason.clone() }).await;
        return Err(failed(reason));
    }
    let got = std::mem::take(&mut *state.hashes.lock().unwrap());
    let mut bad = Vec::new();
    for (i, e) in state.entries.iter().enumerate() {
        if e.is_dir() {
            continue;
        }
        if got[i].is_none() || got[i] != done.hashes[i] {
            bad.push(e.path.clone());
            let _ = tokio::fs::remove_file(state.pdir.join(format!("{i}.part"))).await;
        }
    }
    if !bad.is_empty() {
        let reason = format!("{} file(s) were corrupted in transit: {}", bad.len(), bad.join(", "));
        let _ = wire::write_frame(&mut ctl_s, &Outcome::Failed { reason: reason.clone() }).await;
        return Err(failed(reason));
    }

    let saved = if has_files {
        let st = state.clone();
        let root2 = root.clone();
        match tokio::task::spawn_blocking(move || finalize(&root2, &st.pdir, &st.entries)).await? {
            Ok(saved) => saved,
            Err(e) => {
                let reason = format!("couldn't save files: {e:#}");
                let _ = wire::write_frame(&mut ctl_s, &Outcome::Failed { reason: reason.clone() }).await;
                return Err(failed(reason));
            }
        }
    } else {
        Vec::new()
    };
    if let Some(text) = offer.text {
        shared.emit(Event::TextReceived { id: idhex, from: peer, from_name: sender_name.to_string(), text });
    }
    wire::write_frame(&mut ctl_s, &Outcome::Ok).await?;
    ctl_s.finish()?;
    Ok(saved)
}

pub fn partial_dir(root: &Path, peer: &EndpointId, id: &TransferId) -> PathBuf {
    root.join(PARTIAL_DIR).join(format!("{}-{}", &peer.to_string()[..16], hex(id)))
}

/// Returns resume offsets: if a previous attempt of this exact transfer left
/// partial files, continue from their sizes; otherwise start fresh.
async fn prepare_partial(pdir: &Path, entries: &[Entry]) -> Result<Vec<u64>> {
    let manifest = pdir.join("manifest");
    let previous: Option<Vec<Entry>> =
        tokio::fs::read(&manifest).await.ok().and_then(|b| postcard::from_bytes(&b).ok());
    if previous.as_deref() == Some(entries) {
        let mut offsets = Vec::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            let have = match tokio::fs::metadata(pdir.join(format!("{i}.part"))).await {
                Ok(m) if !e.is_dir() => m.len().min(e.size()),
                _ => 0,
            };
            offsets.push(have);
        }
        return Ok(offsets);
    }
    match tokio::fs::remove_dir_all(pdir).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("clearing old partial files"),
    }
    tokio::fs::create_dir_all(pdir).await.context("creating partial folder")?;
    tokio::fs::write(&manifest, postcard::to_allocvec(entries)?).await?;
    Ok(vec![0; entries.len()])
}

/// Reads one data stream; returns how many files it completed.
async fn recv_stream(state: Arc<RecvState>, mut uni: RecvStream) -> Result<usize> {
    let mut count = 0;
    while let Some(h) = wire::read_frame::<FileHeader>(&mut uni).await? {
        let i = h.index as usize;
        let entry = state.entries.get(i).ok_or_else(|| anyhow!("peer sent an invalid file index"))?;
        let EntryKind::File { size } = entry.kind else {
            bail!("peer sent data for a folder");
        };
        {
            let mut claimed = state.claimed.lock().unwrap();
            if claimed[i] {
                bail!("peer sent {} twice", entry.path);
            }
            claimed[i] = true;
        }
        if h.offset != state.offsets[i] || h.offset.checked_add(h.len) != Some(size) {
            bail!("peer sent an invalid header for {}", entry.path);
        }
        let part = state.pdir.join(format!("{i}.part"));
        let mut f = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)
            .await
            .with_context(|| format!("opening {}", part.display()))?;
        f.set_len(h.offset).await?;
        let mut hasher = blake3::Hasher::new();
        if h.offset > 0 {
            let mut buf = vec![0u8; CHUNK];
            f.seek(SeekFrom::Start(0)).await?;
            let mut left = h.offset;
            while left > 0 {
                let want = left.min(CHUNK as u64) as usize;
                let n = f.read(&mut buf[..want]).await?;
                if n == 0 {
                    bail!("partial file shrank");
                }
                hasher.update(&buf[..n]);
                left -= n as u64;
            }
        }
        f.seek(SeekFrom::Start(h.offset)).await?;
        let mut w = BufWriter::with_capacity(CHUNK, f);
        let mut left = h.len;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let chunk = uni
                .read_chunk(want)
                .await?
                .ok_or_else(|| anyhow!("connection ended in the middle of {}", entry.path))?;
            hasher.update(&chunk);
            w.write_all(&chunk).await?;
            state.progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            left -= chunk.len() as u64;
        }
        w.flush().await?;
        state.hashes.lock().unwrap()[i] = Some(*hasher.finalize().as_bytes());
        count += 1;
    }
    Ok(count)
}

/// Serializes the "pick a free name, then rename" step across concurrent
/// transfers so two transfers can never claim the same final name.
static FINALIZE: Mutex<()> = Mutex::new(());

/// Moves verified files from the partial folder into the download folder.
/// Top-level names that already exist get " (1)", " (2)", … appended.
/// Returns the final top-level paths.
fn finalize(root: &Path, pdir: &Path, entries: &[Entry]) -> Result<Vec<PathBuf>> {
    let _g = FINALIZE.lock().unwrap();
    let mut mapping: HashMap<&str, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut tops = Vec::new();
    for e in entries {
        let top = e.path.split('/').next().expect("validated");
        if !mapping.contains_key(top) {
            let is_dir = e.is_dir() || e.path.contains('/');
            let name = unique_name(root, top, is_dir, &mut taken);
            tops.push(root.join(&name));
            mapping.insert(top, name);
        }
    }
    let dest_of = |e: &Entry| -> Result<PathBuf> {
        let rel = sanitize::safe_relative(&e.path)?;
        let mut comps = rel.components();
        let top = comps.next().expect("non-empty").as_os_str().to_str().expect("utf8");
        let base = root.join(&mapping[top]);
        let rest = comps.as_path();
        // Joining an empty path would add a trailing separator ("a.txt/").
        Ok(if rest.as_os_str().is_empty() { base } else { base.join(rest) })
    };
    for (i, e) in entries.iter().enumerate() {
        let dest = dest_of(e)?;
        match e.kind {
            EntryKind::Dir => std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?,
            EntryKind::File { .. } => {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
                }
                std::fs::rename(pdir.join(format!("{i}.part")), &dest)
                    .with_context(|| format!("saving {}", dest.display()))?;
                apply_metadata(&dest, e);
            }
        }
    }
    // Folder times last (adding files changes them), deepest first.
    for e in entries.iter().rev().filter(|e| e.is_dir()) {
        if let Ok(dest) = dest_of(e) {
            apply_metadata(&dest, e);
        }
    }
    if let Err(e) = std::fs::remove_dir_all(pdir) {
        warn!("couldn't remove {}: {e}", pdir.display());
    }
    Ok(tops)
}

fn apply_metadata(path: &Path, e: &Entry) {
    if let Some(t) = e.mtime {
        let _ = filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(t, 0));
    }
    #[cfg(unix)]
    if e.executable {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path) {
            let mut p = m.permissions();
            // Owner/group/other execute where read is allowed; never setuid.
            let mode = p.mode() & 0o777;
            p.set_mode(mode | ((mode & 0o444) >> 2));
            let _ = std::fs::set_permissions(path, p);
        }
    }
}

/// `name`, or `name (1)`, `name (2)`… — first one free in `root`.
pub fn unique_name(root: &Path, name: &str, is_dir: bool, taken: &mut HashSet<String>) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(pos) if !is_dir && pos > 0 => (&name[..pos], Some(&name[pos + 1..])),
        _ => (name, None),
    };
    let mut candidate = name.to_string();
    let mut n = 1;
    while std::fs::symlink_metadata(root.join(&candidate)).is_ok()
        || taken.contains(&sanitize::collision_key(&candidate))
        || candidate == PARTIAL_DIR
    {
        candidate = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        n += 1;
    }
    taken.insert(sanitize::collision_key(&candidate));
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();
        std::fs::create_dir(dir.path().join("Docs")).unwrap();
        let mut taken = HashSet::new();
        assert_eq!(unique_name(dir.path(), "a.txt", false, &mut taken), "a (1).txt");
        assert_eq!(unique_name(dir.path(), "Docs", true, &mut taken), "Docs (1)");
        assert_eq!(unique_name(dir.path(), "new.tar.gz", false, &mut taken), "new.tar.gz");
        assert_eq!(unique_name(dir.path(), "NEW.tar.gz", false, &mut taken), "NEW.tar (1).gz");
        assert_eq!(unique_name(dir.path(), ".bashrc", false, &mut taken), ".bashrc");
        assert_eq!(unique_name(dir.path(), PARTIAL_DIR, true, &mut taken), ".partial (1)");
    }
}
