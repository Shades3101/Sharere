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
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter},
    sync::mpsc,
    task::JoinSet,
};
use tracing::{debug, warn};

use crate::{
    direct,
    events::{Direction, Event, TransferInfo},
    hashmemo::{self, SaveOnExit, Stamp},
    hello::clean_name,
    netpath::PathKind,
    node::AcceptMode,
    proto::{
        close, features, hex, Done, Entry, EntryKind, FileHeader, Offer, Outcome, Reply, SlowReason, TransferId, ALPN,
        DATA_STREAMS, MAX_ENTRIES, MAX_MTIME, MAX_TEXT,
    },
    sanitize,
    shared::{Ask, CancelFlag, Shared},
    slow,
    store::Store,
    wire,
};

const CHUNK: usize = 1024 * 1024;
/// Name of the hidden folder (inside the download folder) holding
/// in-progress files.
pub const PARTIAL_DIR: &str = ".partial";
/// Keep this much disk space free after a transfer.
const DISK_MARGIN: u64 = 64 * 1024 * 1024;
/// After the connection drops, a send keeps reconnecting until no data has
/// moved, and the other device hasn't answered, for this long. (Wi-Fi can vanish for minutes: a laptop's adapter
/// changing power mode, roaming, a microwave.)
const RECONNECT_PATIENCE: Duration = Duration::from_secs(10 * 60);
/// Longest pause between reconnection attempts.
const MAX_RECONNECT_PAUSE: Duration = Duration::from_secs(20);
/// Forcing a file onto the disk ("fsync") costs several milliseconds each
/// on some systems (macOS especially), whatever the file's size. So before
/// reporting success we force out every file of at least this size…
const SYNC_LARGE_FILE: u64 = 8 * 1024 * 1024;
/// …and every file when the transfer is a handful of items (documents,
/// photos). A transfer of thousands of small files would crawl if each one
/// were forced out, so those are left to the OS, which writes them within
/// seconds anyway.
const SYNC_SMALL_BATCH: usize = 64;
/// Headroom kept below the frame limit when checking an offer's size.
const FRAME_HEADROOM: usize = 64 * 1024;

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

/// Aborts a background task when dropped (so it can't outlive its transfer).
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ───────────────────────── collecting local files ─────────────────────────

/// Something in the selection that won't be sent, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

/// Files and folders selected for sending.
#[derive(Debug, Clone)]
pub struct Selection {
    pub entries: Vec<Entry>,
    /// Source path for each entry (`None` for folders).
    pub sources: Vec<Option<PathBuf>>,
    /// Items inside the selected folders that are left out.
    pub skipped: Vec<Skipped>,
}

impl Selection {
    pub fn empty() -> Self {
        Self { entries: vec![], sources: vec![], skipped: vec![] }
    }
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(Entry::size).sum()
    }
    pub fn file_count(&self) -> u64 {
        self.entries.iter().filter(|e| !e.is_dir()).count() as u64
    }
}

/// The name a selected item is sent under.
fn top_name(p: &Path) -> Result<String> {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let from = |q: &Path| q.file_name().and_then(|n| n.to_str()).map(str::to_string);
    if let Some(n) = from(&abs).filter(|n| n != "." && n != "..") {
        return Ok(n);
    }
    // "." or ".." or a drive/volume root: resolve, then fall back to a
    // readable label like "D" for "D:\".
    if let Some(n) = p.canonicalize().ok().as_deref().and_then(from) {
        return Ok(n);
    }
    let label: String = abs.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect();
    Ok(if label.is_empty() { "Drive".into() } else { label })
}

/// Builds the entry list for `paths` (files and/or folders, recursively).
///
/// Items the user picked directly must be sendable. Inside folders,
/// anything that can't be sent — links, special files, unreadable files or
/// folders, names another OS can't store, names that clash — is skipped
/// and reported in [`Selection::skipped`] instead of failing everything.
pub fn collect(paths: &[PathBuf]) -> Result<Selection> {
    let mut sel = Selection::empty();
    let mut taken: HashSet<String> = HashSet::new();
    for p in paths {
        let meta = std::fs::metadata(p).with_context(|| format!("can't open {}", p.display()))?;
        let raw = top_name(p)?;
        sanitize::check_component(&raw)
            .map_err(|e| anyhow!("can't send \"{}\": {e}. Rename it first.", p.display()))?;
        // Two picked items with the same name (from different folders) get
        // numbered, like the receiver does.
        let name = unique_in(&raw, meta.is_dir(), &mut taken);
        if meta.is_file() {
            std::fs::File::open(p).with_context(|| format!("can't read {}", p.display()))?;
            sel.entries.push(entry(name, &meta));
            sel.sources.push(Some(p.to_path_buf()));
        } else if meta.is_dir() {
            sel.entries.push(entry(name.clone(), &meta));
            sel.sources.push(None);
            collect_dir(p, &name, &mut sel)?;
        } else {
            bail!("{} is not a file or folder", p.display());
        }
    }
    sanitize::check_entries(sel.entries.iter().map(|e| (e.path.as_str(), e.is_dir())))
        .map_err(|e| anyhow!("can't send this selection: {e}"))?;
    check_offer_size(&sel.entries)?;
    Ok(sel)
}

fn collect_dir(root: &Path, name: &str, sel: &mut Selection) -> Result<()> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut it = walkdir::WalkDir::new(root).min_depth(1).follow_links(false).sort_by_file_name().into_iter();
    while let Some(item) = it.next() {
        let item = match item {
            Ok(i) => i,
            Err(e) => {
                // Unreadable subfolder (e.g. a drive's ".Spotlight-V100" or
                // "System Volume Information"): skip it and keep going.
                let path = e.path().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
                sel.skipped.push(Skipped { path, reason: "can't be read".into() });
                continue;
            }
        };
        let ft = item.file_type();
        let skip = |sel: &mut Selection, reason: &str| {
            sel.skipped.push(Skipped { path: item.path().to_path_buf(), reason: reason.into() });
        };
        if ft.is_symlink() {
            skip(sel, "links aren't sent");
            continue;
        }
        if !(ft.is_dir() || ft.is_file()) {
            skip(sel, "special files aren't sent");
            continue;
        }
        let rel = item.path().strip_prefix(root)?;
        let mut path = name.to_string();
        let mut bad = None;
        for comp in rel.components() {
            match comp.as_os_str().to_str() {
                Some(c) => {
                    if let Err(e) = sanitize::check_component(c) {
                        bad = Some(format!("its name can't be used on every computer ({e})"));
                    }
                    path.push('/');
                    path.push_str(c);
                }
                None => bad = Some("its name isn't valid text".into()),
            }
        }
        if bad.is_none() && !seen.insert(sanitize::collision_key(&path)) {
            bad = Some("another item has the same name apart from upper/lower case".into());
        }
        if let Some(reason) = bad {
            skip(sel, &reason);
            if ft.is_dir() {
                it.skip_current_dir();
            }
            continue;
        }
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => {
                skip(sel, "can't be read");
                continue;
            }
        };
        if ft.is_file() && std::fs::File::open(item.path()).is_err() {
            skip(sel, "can't be read (it may be locked or protected)");
            continue;
        }
        sel.entries.push(entry(path, &meta));
        sel.sources.push(ft.is_file().then(|| item.path().to_path_buf()));
    }
    Ok(())
}

/// The offer must fit in one control message.
fn check_offer_size(entries: &[Entry]) -> Result<()> {
    let too_many =
        || failed(format!("too many files in one send ({}); please send the folder in smaller parts", entries.len()));
    if entries.len() > MAX_ENTRIES {
        return Err(too_many());
    }
    let probe =
        Offer { transfer_id: [0; 16], sender_name: "x".repeat(64), entries: entries.to_vec(), text: None, features: 0 };
    if wire::encoded_len(&probe)? + FRAME_HEADROOM > wire::MAX_FRAME {
        return Err(too_many());
    }
    Ok(())
}

fn unique_in(name: &str, is_dir: bool, taken: &mut HashSet<String>) -> String {
    let (stem, ext) = split_ext(name, is_dir);
    let mut candidate = name.to_string();
    let mut n = 1;
    while taken.contains(&sanitize::collision_key(&candidate)) {
        candidate = numbered(stem, ext, n);
        n += 1;
    }
    taken.insert(sanitize::collision_key(&candidate));
    candidate
}

fn entry(path: String, meta: &std::fs::Metadata) -> Entry {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .filter(|t| (0..=MAX_MTIME).contains(t));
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

fn folder_count(entries: &[Entry]) -> u64 {
    entries.iter().filter(|e| e.is_dir()).count() as u64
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

/// The connection broke (silence, reset, network gone) or the sender quit
/// Sharere, as opposed to either side stopping the transfer on purpose:
/// it can be resumed.
fn connection_lost(conn: &Connection) -> bool {
    conn.close_reason().is_some_and(resumable)
}

fn resumable(why: ConnectionError) -> bool {
    match why {
        ConnectionError::TimedOut | ConnectionError::Reset | ConnectionError::ConnectionClosed(_) => true,
        // The QUIC library here gave up on the connection, e.g. too many
        // gaps in a stream after heavy loss (noq#891). The sender sees that
        // as `ConnectionClosed` and reconnects.
        ConnectionError::TransportError(_) => true,
        // An unfinished transfer "closed normally": the sender shut down.
        ConnectionError::ApplicationClosed(ac) => ac.error_code == close::OK.into(),
        _ => false,
    }
}

/// Whether a send should stop reconnecting: no data has moved since
/// `moved_at` and the receiver hasn't answered since `heard_at`, for
/// [`RECONNECT_PATIENCE`].
pub fn out_of_patience(
    moved_at: std::time::Instant,
    heard_at: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    let last = heard_at.map_or(moved_at, |h| h.max(moved_at));
    now.saturating_duration_since(last) >= RECONNECT_PATIENCE
}

/// Pause before reconnection attempt `attempt + 1`: 1, 2, 4, 8, 16, then
/// 20 seconds.
pub fn reconnect_pause(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.saturating_sub(1).min(5)).min(MAX_RECONNECT_PAUSE)
}

/// One line per finished transfer, so a slow or failed one can be traced.
fn log_outcome(verb: &str, id: &str, result: &Result<impl Sized>, total: u64, started: std::time::Instant) {
    let secs = started.elapsed().as_secs_f64();
    match result {
        Ok(_) => tracing::info!(
            id,
            bytes = total,
            secs = format!("{secs:.0}"),
            mb_per_s = format!("{:.1}", total as f64 / 1e6 / secs.max(0.001)),
            "{verb}"
        ),
        Err(e) => tracing::info!(id, secs = format!("{secs:.0}"), "not {verb}: {e:#}"),
    }
}

fn spawn_progress(shared: Arc<Shared>, id: String, done: Arc<AtomicU64>, total: u64) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut last = u64::MAX;
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = done.load(Ordering::Relaxed);
            if now != last {
                last = now;
                shared.emit(Event::Progress { id: id.clone(), done: now, total });
            }
        }
    }))
}

// ───────────────────────────── sending ─────────────────────────────

/// Sends `selection` and/or `text`. Runs until the transfer finishes;
/// progress is reported through events. Retries automatically (resuming)
/// if the connection drops; `resolve` is asked for the device's current
/// address before each attempt.
#[allow(clippy::too_many_arguments)]
pub async fn send(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    resolve: impl Fn() -> EndpointAddr,
    peer_name: String,
    selection: Selection,
    text: Option<String>,
    id: Option<TransferId>,
) -> Result<TransferId> {
    if text.as_ref().is_some_and(|t| t.len() > MAX_TEXT) {
        bail!("text is too long (the limit is {} KB)", MAX_TEXT / 1024);
    }
    if selection.entries.is_empty() && text.is_none() {
        bail!("nothing to send");
    }
    let peer = resolve().id;
    let id: TransferId = id.unwrap_or_else(rand::random);
    let idhex = hex(&id);
    let total = selection.total_bytes();
    let info = TransferInfo {
        id: idhex.clone(),
        direction: Direction::Send,
        peer,
        peer_name,
        files: selection.file_count(),
        folders: folder_count(&selection.entries),
        total_bytes: total,
        names: top_names(&selection.entries),
        has_text: text.is_some(),
    };
    let offer = Offer {
        transfer_id: id,
        sender_name: shared.device_name(),
        entries: selection.entries.clone(),
        text,
        features: features::HINTS,
    };
    let cancel = shared.begin(id, peer, true);
    tracing::info!(id = %idhex, files = info.files, bytes = total, "sending");
    shared.emit(Event::Started { transfer: info });
    let started = std::time::Instant::now();
    let progress = Arc::new(AtomicU64::new(0));
    let ticker = spawn_progress(shared.clone(), idhex.clone(), progress.clone(), total);
    let sources = Arc::new(selection.sources);

    let mut attempt = 0;
    // Patience is counted from the last time the receiver had more data or
    // answered: a busy receiver (re-checking gigabytes on a swamped disk)
    // must not use it up while it's still there.
    let (mut best, mut moved_at) = (0u64, std::time::Instant::now());
    let heard = Mutex::new(None);
    let result = loop {
        attempt += 1;
        let attempt_fut = send_once(endpoint, shared, resolve(), &offer, &sources, &progress, &heard, attempt);
        let r = tokio::select! {
            r = attempt_fut => r,
            _ = cancel.wait() => Err(TransferError::Cancelled.into()),
        };
        match r {
            Ok(()) => break Ok(()),
            Err(_) if cancel.is_set() => break Err(TransferError::Cancelled.into()),
            // Declined, refused, another version, never reachable: final.
            Err(e) if e.downcast_ref::<TransferError>().is_some() => break Err(e),
            Err(e) => {
                let done = progress.load(Ordering::Relaxed);
                if done > best {
                    (best, moved_at) = (done, std::time::Instant::now());
                }
                if out_of_patience(moved_at, *heard.lock().unwrap(), std::time::Instant::now()) {
                    break Err(e.context("the connection was lost and couldn't be restored"));
                }
                warn!(id = %idhex, attempt, done, "send interrupted, reconnecting: {e:#}");
                shared.emit(Event::Reconnecting { id: idhex.clone() });
                let pause = reconnect_pause(attempt);
                tokio::select! {
                    _ = tokio::time::sleep(pause) => {}
                    _ = cancel.wait() => break Err(TransferError::Cancelled.into()),
                }
            }
        }
    };
    log_outcome("sent", &idhex, &result, total, started);
    drop(ticker);
    shared.end(&id);
    // Keep what was checked for a "Try again", unless it's over for good.
    let over = match &result {
        Ok(()) => true,
        Err(e) => matches!(e.downcast_ref(), Some(TransferError::Cancelled | TransferError::Declined(_))),
    };
    if over {
        shared.memo.forget(peer, &id);
    }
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

#[allow(clippy::too_many_arguments)]
async fn send_once(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    addr: EndpointAddr,
    offer: &Offer,
    sources: &Arc<Vec<Option<PathBuf>>>,
    progress: &Arc<AtomicU64>,
    heard: &Mutex<Option<std::time::Instant>>,
    attempt: u32,
) -> Result<()> {
    let id = offer.transfer_id;
    let peer = addr.id;
    let conn = match wire::connect(endpoint, addr, ALPN).await {
        Ok(c) => c,
        // Another Sharere version: retrying won't help.
        Err(e) if e.to_string() == wire::OTHER_VERSION => return Err(failed(wire::OTHER_VERSION)),
        // Unreachable on the first try: the device is off or elsewhere —
        // say so right away rather than retrying.
        Err(_) if attempt == 1 => return Err(failed(wire::UNREACHABLE)),
        Err(e) => return Err(e),
    };
    if conn.remote_id() != peer {
        bail!("connected to the wrong device");
    }
    shared.set_conn(id, &conn);
    let res = send_on(endpoint, shared, &conn, offer, sources, progress, heard).await;
    match &res {
        Ok(()) => conn.close(close::OK.into(), b"done"),
        Err(_) if peer_cancelled(&conn) => return Err(TransferError::Cancelled.into()),
        Err(_) if closed_with(&conn, close::NOT_PAIRED) => {
            return Err(failed("the other device doesn't recognise this one any more — pair them again"))
        }
        Err(e) if e.downcast_ref::<TransferError>().is_some() => conn.close(close::ERROR.into(), b"error"),
        Err(_) if closed_with(&conn, close::ERROR) => {
            return Err(failed("the other device ran into a problem and stopped the transfer"))
        }
        Err(_) => {}
    }
    res
}

async fn send_on(
    endpoint: &Endpoint,
    shared: &Arc<Shared>,
    conn: &Connection,
    offer: &Offer,
    sources: &Arc<Vec<Option<PathBuf>>>,
    progress: &Arc<AtomicU64>,
    heard: &Mutex<Option<std::time::Instant>>,
) -> Result<()> {
    let (mut ctl_s, mut ctl_r) = conn.open_bi().await?;
    wire::write_frame(&mut ctl_s, offer).await?;
    let reply: Reply = wire::expect_frame(&mut ctl_r).await?;
    let offsets = match reply {
        Reply::Decline { reason } => return Err(TransferError::Declined(clean_text(&reason)).into()),
        Reply::Completed => return Ok(()),
        Reply::Accept { offsets } => offsets,
    };
    *heard.lock().unwrap() = Some(std::time::Instant::now());
    let entries = Arc::new(offer.entries.clone());
    if offsets.len() != entries.len() || offsets.iter().zip(entries.iter()).any(|(o, e)| *o > e.size()) {
        return Err(failed("the other device sent an invalid reply"));
    }
    let have: u64 = offsets.iter().sum();
    progress.store(have, Ordering::Relaxed);
    let offsets = Arc::new(offsets);

    // Through a relay: look for a direct path first, before the relay is
    // busy with file data.
    let idhex = hex(&offer.transfer_id);
    let mut hints = Hints::new(shared, &idhex);
    hints.path(conn);
    let left = entries.iter().map(Entry::size).sum::<u64>().saturating_sub(have);
    if left >= direct::WORTH_WAITING {
        direct::settle(endpoint, shared, conn).await;
        hints.path(conn);
    }

    let files: VecDeque<usize> = (0..entries.len()).filter(|&i| !entries[i].is_dir()).collect();
    let file_count = files.len() as u64;
    let workers = DATA_STREAMS.min(files.len());
    let queue = Arc::new(Mutex::new(files));
    let mut set = JoinSet::new();
    for _ in 0..workers {
        set.spawn(send_worker(
            shared.clone(),
            offer.transfer_id,
            conn.clone(),
            queue.clone(),
            entries.clone(),
            sources.clone(),
            offsets.clone(),
            progress.clone(),
        ));
    }
    // Watch the control stream while sending: if the receiver has to stop
    // (disk full, damaged data…) it says why, and we stop right away with
    // that reason instead of a generic connection error. It also says why
    // the transfer is slow on its side, if it is.
    let mut said = Said::new(ctl_r);
    let reported = |reason: &str| failed(format!("the other device reported: {}", clean_text(reason)));
    let total = entries.iter().map(Entry::size).sum();
    let (forced, every) = slow_settings(shared);
    let mut watcher = slow::Watcher::new(conn, progress.clone(), total, false, forced);
    let mut looks = looks(every);
    // While it goes through a relay, keep looking for a direct path.
    let nudges = async {
        loop {
            tokio::time::sleep(direct::NUDGE_RUNNING).await;
            if PathKind::of(conn) == Some(PathKind::Relay) {
                direct::nudge(endpoint, conn.remote_id(), &shared.device_name()).await;
            }
        }
    };
    tokio::pin!(nudges);
    let sent: Result<()> = async {
        loop {
            tokio::select! {
                _ = &mut nudges => {}
                r = set.join_next() => match r {
                    None => break,
                    Some(r) => {
                        if let Err(e) = r.context("send worker panicked")? {
                            if e.downcast_ref::<TransferError>().is_none() {
                                let o = tokio::time::timeout(Duration::from_secs(2), said.outcome(&mut hints)).await;
                                if let Ok(Ok(Outcome::Failed { reason })) = o {
                                    return Err(reported(&reason));
                                }
                            }
                            return Err(e);
                        }
                    }
                },
                o = said.next() => match o? {
                    Outcome::Hint(h) => hints.there(h),
                    Outcome::Failed { reason } => return Err(reported(&reason)),
                    Outcome::Ok => return Err(failed("the other device ended the transfer early")),
                },
                _ = looks.tick() => {
                    hints.path(conn);
                    if let Some(h) = watcher.look().await {
                        hints.here(h);
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    // Stopped workers note how far they checked (`hashmemo`) before the
    // next attempt starts.
    set.shutdown().await;
    // How it ended up is what the device list keeps showing.
    hints.path(conn);
    sent?;
    wire::write_frame(&mut ctl_s, &Done { files: file_count }).await?;
    ctl_s.finish()?;
    match said.outcome(&mut hints).await? {
        Outcome::Failed { reason } => Err(reported(&reason)),
        _ => Ok(()),
    }
}

/// Reads the receiver's control messages in the background, so waiting for
/// one can sit in a `select!` next to other work.
struct Said {
    rx: mpsc::Receiver<Result<Outcome>>,
    _task: AbortOnDrop,
}

impl Said {
    fn new(mut ctl_r: RecvStream) -> Self {
        let (tx, rx) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            loop {
                let frame = wire::expect_frame::<Outcome>(&mut ctl_r).await;
                let last = !matches!(frame, Ok(Outcome::Hint(_)));
                if tx.send(frame).await.is_err() || last {
                    break;
                }
            }
        });
        Self { rx, _task: AbortOnDrop(task) }
    }

    async fn next(&mut self) -> Result<Outcome> {
        self.rx.recv().await.unwrap_or_else(|| Err(anyhow!("peer closed the stream unexpectedly")))
    }

    /// The final word (`Ok` or `Failed`), passing on hints meanwhile.
    async fn outcome(&mut self, hints: &mut Hints<'_>) -> Result<Outcome> {
        loop {
            match self.next().await? {
                Outcome::Hint(h) => hints.there(h),
                o => return Ok(o),
            }
        }
    }
}

/// What the window shows about why a transfer is slow. Emits
/// [`Event::Slow`] when that changes, and clears it when dropped (the
/// attempt ended).
struct Hints<'a> {
    shared: &'a Arc<Shared>,
    id: &'a str,
    here: Option<SlowReason>,
    there: Option<SlowReason>,
    path: Option<PathKind>,
}

impl<'a> Hints<'a> {
    fn new(shared: &'a Arc<Shared>, id: &'a str) -> Self {
        Self { shared, id, here: None, there: None, path: None }
    }
    /// Emits [`Event::Path`] when the way the connection goes changes
    /// (e.g. from a relay to a direct path after hole punching), and logs it.
    fn path(&mut self, conn: &Connection) {
        if let Some(p) = PathKind::of(conn).filter(|p| Some(*p) != self.path) {
            self.path = Some(p);
            // The kind only, never the address: logs get shared.
            tracing::info!(id = self.id, route = p.describe(), "route");
            self.shared.emit(Event::Path { id: self.id.to_string(), path: p });
            if p != PathKind::Relay {
                self.shared.note_direct(conn.remote_id(), true);
            }
            self.shared.routes.lock().unwrap().insert(conn.remote_id(), p);
            self.shared.routes_changed.notify_one();
        }
    }
    fn here(&mut self, h: Option<SlowReason>) {
        if h != self.here {
            self.here = h;
            self.emit();
        }
    }
    fn there(&mut self, h: Option<SlowReason>) {
        if h != self.there {
            self.there = h;
            self.emit();
        }
    }
    fn emit(&self) {
        self.shared.emit(Event::Slow { id: self.id.to_string(), here: self.here, there: self.there });
    }
}

impl Drop for Hints<'_> {
    fn drop(&mut self) {
        if self.here.is_some() || self.there.is_some() {
            (self.here, self.there) = (None, None);
            self.emit();
        }
    }
}

/// How the slow-transfer check runs: normally measured every
/// [`slow::EVERY`]; tests force a reason and a quicker pace.
fn slow_settings(shared: &Shared) -> (Option<SlowReason>, Duration) {
    match shared.config.slow_test {
        Some((reason, every)) => (Some(reason), every),
        None => (None, slow::EVERY),
    }
}

/// Ticks for the slow-transfer check, the first one after `every`.
fn looks(every: Duration) -> tokio::time::Interval {
    let mut i = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    i
}

#[allow(clippy::too_many_arguments)]
async fn send_worker(
    shared: Arc<Shared>,
    id: TransferId,
    conn: Connection,
    queue: Arc<Mutex<VecDeque<usize>>>,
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
        let entry = &entries[i];
        let size = entry.size();
        let offset = offsets[i];
        let path = sources[i].as_ref().expect("files always have a source");
        let changed = || failed(format!("{} changed while it was being sent — try again", path.display()));
        let mut f =
            tokio::fs::File::open(path).await.map_err(|e| failed(format!("can't read {}: {e}", path.display())))?;
        low_io_priority(&f);
        let read_err = |e: std::io::Error| failed(format!("reading {}: {e}", path.display()));
        // Hash the part the receiver already has: from where this app got
        // to in an earlier attempt, if it can (see `hashmemo`).
        let key = hashmemo::Key { peer: conn.remote_id(), id, index: i as u32, sending: true };
        let (from, mut hasher) =
            shared.memo.resume(key, offset, Stamp::of(path)).unwrap_or_else(|| (0, blake3::Hasher::new()));
        let mut keep = SaveOnExit::new(&shared.memo, key, path);
        // Keep the starting point, in case this attempt ends while hashing.
        keep.notes.note(from, &hasher);
        if offset > from {
            shared.memo.note_reread(offset - from);
            hasher = hash_range(path.clone(), hasher, from, offset).await.map_err(read_err)?.ok_or_else(changed)?;
        }
        f.seek(SeekFrom::Start(offset)).await.map_err(read_err)?;
        keep.notes.note(offset, &hasher);
        wire::write_frame(s, &FileHeader { index: i as u32, offset, len: size - offset }).await?;
        let mut left = size - offset;
        let (mut pos, mut noted) = (offset, offset);
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let n = f.read(&mut buf[..want]).await.map_err(read_err)?;
            if n == 0 {
                return Err(changed());
            }
            hasher.update(&buf[..n]);
            s.write_all(&buf[..n]).await?;
            progress.fetch_add(n as u64, Ordering::Relaxed);
            left -= n as u64;
            pos += n as u64;
            if pos - noted >= hashmemo::EVERY {
                keep.notes.note(pos, &hasher);
                noted = pos;
            }
        }
        keep.notes.note(size, &hasher);
        // The file must not have grown or been rewritten while we read it,
        // or the receiver would get a mix of old and new contents.
        if f.read(&mut buf[..1]).await.map_err(read_err)? != 0 {
            return Err(changed());
        }
        let now = tokio::fs::metadata(path).await.map_err(read_err)?;
        let mtime = now.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
        if now.len() != size || (entry.mtime.is_some() && mtime != entry.mtime) {
            return Err(changed());
        }
        s.write_all(hasher.finalize().as_bytes()).await?;
    }
    if let Some(mut s) = stream {
        s.finish()?;
    }
    Ok(())
}

/// Windows: reads and writes of transfer files step aside for everything
/// else that needs the disk (other apps, and Windows loading swapped-out
/// memory back, e.g. Sharere's own window). On a PC short of memory, full
/// speed disk use by a transfer made every window lag. With nothing else
/// waiting, low-priority I/O runs at full speed. Elsewhere: nothing.
#[cfg(windows)]
fn low_io_priority(f: &impl std::os::windows::io::AsRawHandle) {
    use windows_sys::Win32::Storage::FileSystem::{
        FileIoPriorityHintInfo, IoPriorityHintLow, SetFileInformationByHandle, FILE_IO_PRIORITY_HINT_INFO,
    };
    let info = FILE_IO_PRIORITY_HINT_INFO { PriorityHint: IoPriorityHintLow };
    // SAFETY: a valid open handle and a correctly sized struct; a failure
    // only means normal priority.
    unsafe {
        SetFileInformationByHandle(
            f.as_raw_handle(),
            FileIoPriorityHintInfo,
            (&info as *const FILE_IO_PRIORITY_HINT_INFO).cast(),
            std::mem::size_of::<FILE_IO_PRIORITY_HINT_INFO>() as u32,
        );
    }
}
#[cfg(not(windows))]
fn low_io_priority<T>(_: &T) {}

/// Hashes bytes `from..upto` of the file at `path` into `hasher` (`None`:
/// the file is shorter). Runs on a blocking thread: re-checking gigabytes
/// in the async tasks held up the threads that keep connections going, so
/// incoming packets piled up unread and out of order until the connection
/// failed ("too many gaps in stream buffer").
async fn hash_range(
    path: PathBuf,
    mut hasher: blake3::Hasher,
    from: u64,
    upto: u64,
) -> std::io::Result<Option<blake3::Hasher>> {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(&path)?;
        low_io_priority(&f);
        f.seek(SeekFrom::Start(from))?;
        let mut buf = vec![0u8; CHUNK];
        let mut left = upto.saturating_sub(from);
        while left > 0 {
            let n = f.read(&mut buf[..left.min(CHUNK as u64) as usize])?;
            if n == 0 {
                return Ok(None);
            }
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        Ok(Some(hasher))
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Peer-supplied text shown to the user: no control/formatting characters
/// (except newlines and tabs), bounded length.
/// Fingerprint of everything an offer asks to deliver.
fn offer_digest(o: &Offer) -> [u8; 32] {
    let bytes = postcard::to_allocvec(&(&o.entries, &o.text)).unwrap_or_default();
    *blake3::hash(&bytes).as_bytes()
}

pub fn clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| (!c.is_control() || matches!(c, '\n' | '\t')) && !sanitize::is_deceptive(*c))
        .take(500)
        .collect()
}

// ──────────────────────────── receiving ────────────────────────────

#[derive(Clone)]
pub struct ReceiveHandler {
    shared: Arc<Shared>,
    store: Arc<Store>,
}

impl ReceiveHandler {
    pub fn new(shared: Arc<Shared>, store: Arc<Store>) -> Self {
        Self { shared, store }
    }
}

impl fmt::Debug for ReceiveHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReceiveHandler")
    }
}

impl ProtocolHandler for ReceiveHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Err(e) = receive(&self.shared, &self.store, conn).await {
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

/// Whether an offer needs a yes from the user: always when "ask before
/// receiving" is on, otherwise when the device isn't set to be accepted
/// without asking.
pub fn must_ask(mode: AcceptMode, device_auto_accept: bool) -> bool {
    mode == AcceptMode::Ask || !device_auto_accept
}

async fn decline(ctl_s: &mut SendStream, reason: &str) {
    let _ = wire::write_frame(ctl_s, &Reply::Decline { reason: reason.to_string() }).await;
    let _ = ctl_s.finish();
}

async fn receive(shared: &Arc<Shared>, store: &Store, conn: Connection) -> Result<()> {
    let peer = conn.remote_id();
    let (mut ctl_s, mut ctl_r) = tokio::time::timeout(Duration::from_secs(15), conn.accept_bi()).await??;
    let offer = tokio::time::timeout(Duration::from_secs(30), wire::read_bytes_max(&mut ctl_r, wire::MAX_FRAME))
        .await??
        .context("peer closed the stream unexpectedly")?;
    // The current layout or the older one (0.1/0.2 senders).
    let offer = Offer::decode(&offer).context("decoding message")?;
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
    // A retry of something we already saved in full (the sender missed our
    // final message): just tell it so.
    let digest = offer_digest(&offer);
    if shared.completed(peer, id, digest).is_some() {
        let _ = wire::write_frame(&mut ctl_s, &Reply::Completed).await;
        let _ = ctl_s.finish();
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        return Ok(());
    }
    let info = TransferInfo {
        id: idhex.clone(),
        direction: Direction::Receive,
        peer,
        peer_name: sender_name.clone(),
        files,
        folders: folder_count(&offer.entries),
        total_bytes: total,
        names: top_names(&offer.entries),
        has_text: offer.text.is_some(),
    };

    // Retries of an offer the user already accepted don't ask again; a
    // different offer under the same id does. The device's choice is read
    // now, so a change applies from the next offer on.
    let auto = store.get(&peer).is_some_and(|d| d.auto_accept);
    let ask = must_ask(shared.accept_mode(), auto) && !shared.was_accepted(peer, id, digest);
    if ask {
        match shared.ask(id, peer, info.clone(), &conn).await {
            Ask::Accept => {}
            Ask::Decline => {
                decline(&mut ctl_s, "the other device declined").await;
                shared.emit(Event::Declined { id: idhex, reason: "declined".into() });
                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                return Ok(());
            }
            Ask::Superseded => return Ok(()),
            Ask::Gone => {
                shared.emit(Event::Cancelled { id: idhex });
                return Ok(());
            }
        }
    }
    shared.mark_accepted(peer, id, digest);

    // A retry of the same transfer replaces any older connection for it,
    // and waits until the old handler has stopped writing.
    let lock = shared.transfer_lock(peer, id, &conn);
    let _guard = lock.lock().await;
    // The attempt we waited for may have just finished this transfer.
    if shared.completed(peer, id, digest).is_some() {
        let _ = wire::write_frame(&mut ctl_s, &Reply::Completed).await;
        let _ = ctl_s.finish();
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        return Ok(());
    }
    let cancel = shared.begin(id, peer, false);
    shared.set_conn(id, &conn);
    let progress = Arc::new(AtomicU64::new(0));
    tracing::info!(id = %idhex, bytes = total, "receiving");
    let started = std::time::Instant::now();
    let ticker = spawn_progress(shared.clone(), idhex.clone(), progress.clone(), total);
    let mut accepted = false;
    // The folder in use when the transfer starts (it can be changed in
    // Settings while a transfer runs).
    let root = shared.download_dir();
    let res = receive_accepted(
        shared,
        &root,
        &conn,
        peer,
        &sender_name,
        offer,
        info,
        &mut ctl_s,
        ctl_r,
        &progress,
        &cancel,
        &mut accepted,
    )
    .await;
    drop(ticker);
    let superseded = shared.take_superseded(&conn);
    let cancelled = cancel.is_set() || peer_cancelled(&conn);
    shared.end(&id);
    if !superseded {
        log_outcome("received", &idhex, &res, total, started);
    }
    match &res {
        Ok(saved) => {
            shared.memo.forget(peer, &id);
            shared.forget_accepted(peer, id);
            shared.mark_completed(peer, id, digest, saved.clone());
            shared.emit(Event::Progress { id: idhex.clone(), done: total, total });
            shared.emit(Event::Completed { id: idhex, saved_to: saved.clone() });
        }
        // A newer attempt of this transfer took over; it reports the result.
        Err(_) if superseded => {}
        Err(_) if cancelled => {
            shared.memo.forget(peer, &id);
            shared.forget_accepted(peer, id);
            remove_partial(&root, &peer, &id).await;
            shared.emit(Event::Cancelled { id: idhex });
        }
        // The network dropped out: keep what arrived; the sender reconnects
        // and resumes if it can (it reports a real failure itself).
        Err(e) if accepted && e.downcast_ref::<TransferError>().is_none() && connection_lost(&conn) => {
            shared.mark_accepted(peer, id, digest);
            shared.emit(Event::Interrupted { id: idhex, reason: format!("{e:#}") });
        }
        Err(e) => {
            // A retry of this offer stays accepted for an hour from now.
            shared.mark_accepted(peer, id, digest);
            // Tell the sender what went wrong, so it doesn't retry blindly.
            let reason = format!("{e:#}");
            if accepted {
                let _ = wire::write_frame(&mut ctl_s, &Outcome::Failed { reason: reason.clone() }).await;
            } else {
                decline(&mut ctl_s, &reason).await;
            }
            let _ = ctl_s.finish();
            shared.emit(Event::Failed { id: idhex, error: reason });
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    if res.is_err() && !superseded && !cancelled {
        conn.close(close::ERROR.into(), b"error");
    }
    res.map(|_| ())
}

struct RecvState {
    shared: Arc<Shared>,
    peer: EndpointId,
    id: TransferId,
    entries: Vec<Entry>,
    offsets: Vec<u64>,
    pdir: PathBuf,
    claimed: Mutex<Vec<bool>>,
    progress: Arc<AtomicU64>,
    /// Force every file to disk, not only large ones (small transfers).
    sync_all_files: bool,
}

#[allow(clippy::too_many_arguments)]
async fn receive_accepted(
    shared: &Arc<Shared>,
    root: &Path,
    conn: &Connection,
    peer: EndpointId,
    sender_name: &str,
    offer: Offer,
    info: TransferInfo,
    ctl_s: &mut SendStream,
    ctl_r: RecvStream,
    progress: &Arc<AtomicU64>,
    cancel: &CancelFlag,
    accepted: &mut bool,
) -> Result<Vec<PathBuf>> {
    let id = offer.transfer_id;
    let idhex = hex(&id);
    let root = root.to_path_buf();
    let has_files = !offer.entries.is_empty();
    let pdir = partial_dir(&root, &peer, &id);

    let mut _reservation = None;
    let offsets = if has_files {
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|e| failed(format!("can't create the download folder {}: {e}", root.display())))?;
        check_path_lengths(&root, &offer.entries)?;
        let offsets = prepare_partial(&pdir, &offer.entries).await?;
        // In use again: the stale-data sweep judges age by this.
        let _ = set_mtime(&pdir, filetime::FileTime::now());
        hide_dir(&root.join(PARTIAL_DIR));
        let needed: u64 = offer.entries.iter().zip(&offsets).map(|(e, o)| e.size() - o).sum();
        let avail = fs4::available_space(&root).unwrap_or(u64::MAX);
        let reserved = shared.reserved();
        if needed.saturating_add(reserved).saturating_add(DISK_MARGIN) > avail {
            // Nothing was received yet: don't leave an empty work folder.
            if offsets.iter().all(|o| *o == 0) {
                remove_partial(&root, &peer, &id).await;
            }
            return Err(failed(format!(
                "not enough disk space (needs {} MB, {} MB free)",
                needed / 1_000_000,
                avail.saturating_sub(reserved) / 1_000_000
            )));
        }
        progress.store(offsets.iter().sum(), Ordering::Relaxed);
        _reservation = Some(shared.reserve(needed, progress.clone()));
        offsets
    } else {
        Vec::new()
    };
    progress.store(offsets.iter().sum(), Ordering::Relaxed);
    wire::write_frame(ctl_s, &Reply::Accept { offsets: offsets.clone() }).await?;
    *accepted = true;
    shared.emit(Event::Started { transfer: info });

    let n = offer.entries.len();
    let files_total = offer.entries.iter().filter(|e| !e.is_dir()).count();
    let total: u64 = offer.entries.iter().map(Entry::size).sum();
    // Senders from 0.3 on want to hear why the transfer is slow here.
    let tell_sender = offer.features & features::HINTS != 0;
    let state = Arc::new(RecvState {
        shared: shared.clone(),
        peer,
        id,
        pdir: pdir.clone(),
        entries: offer.entries,
        offsets,
        claimed: Mutex::new(vec![false; n]),
        progress: progress.clone(),
        sync_all_files: files_total <= SYNC_SMALL_BATCH,
    });

    let mut ctl_r = ctl_r;
    let mut ctl_task = Some(tokio::spawn(async move { wire::expect_frame::<Done>(&mut ctl_r).await }));
    let mut done: Option<Done> = None;
    let mut completed = 0usize;
    let mut set = JoinSet::new();
    let mut hints = Hints::new(shared, &idhex);
    hints.path(conn);
    let (forced, every) = slow_settings(shared);
    let mut watcher = slow::Watcher::new(conn, progress.clone(), total, true, forced);
    let mut looks = looks(every);
    let received: Result<()> = async {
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
            // The sender says it's finished, nothing is in flight, yet
            // files are missing: don't wait forever.
            _ = tokio::time::sleep(Duration::from_secs(30)), if done.is_some() && set.is_empty() => {
                bail!("the sender finished without sending every file");
            }
            _ = looks.tick() => {
                hints.path(conn);
                if let Some(h) = watcher.look().await {
                    hints.here(h);
                    if tell_sender {
                        // Best effort: a lost hint only means a missing tip.
                        let _ = tokio::time::timeout(Duration::from_secs(2), wire::write_frame(ctl_s, &Outcome::Hint(h))).await;
                    }
                }
            }
        }
    }
        Ok(())
    }
    .await;
    // Workers whose connection dropped stop by themselves (finishing their
    // writes, so their notes stay valid); give them a moment, then stop
    // any still running.
    let _ = tokio::time::timeout(Duration::from_secs(2), async { while set.join_next().await.is_some() {} }).await;
    set.shutdown().await;
    hints.path(conn);
    received?;
    drop(hints);
    if done.is_some_and(|d| d.files != files_total as u64) {
        bail!("the sender reported a different number of files");
    }
    // Last chance to honour a cancel: once files start moving into place we
    // finish the job and report it, rather than leaving half a folder.
    if cancel.is_set() || conn.close_reason().is_some() {
        return Err(TransferError::Cancelled.into());
    }

    let saved = if has_files {
        let st = state.clone();
        // Each sending device gets its own folder in the download folder.
        let dest = root.join(sanitize::device_folder(sender_name));
        tokio::task::spawn_blocking(move || finalize(&dest, &st.pdir, &st.entries))
            .await?
            .map_err(|e| failed(format!("couldn't save the files: {e:#}")))?
    } else {
        Vec::new()
    };
    if let Some(text) = offer.text {
        shared.emit(Event::TextReceived { id: idhex, from: peer, from_name: sender_name.to_string(), text });
    }
    // The files are saved; a lost final message must not turn this into a
    // failure (a retry is answered from the completed list).
    let _ = wire::write_frame(ctl_s, &Outcome::Ok).await;
    let _ = ctl_s.finish();
    Ok(saved)
}

/// macOS refuses paths longer than 1023 bytes; fail up front instead of
/// after the whole download.
fn check_path_lengths(root: &Path, entries: &[Entry]) -> Result<()> {
    if cfg!(target_os = "macos") {
        // Leave room for " (99)" being added to the top-level name.
        let base = root.as_os_str().len() + 8;
        if let Some(e) = entries.iter().find(|e| base + e.path.len() >= 1024) {
            return Err(failed(format!("\"{}\" has a path too long to save on this Mac", e.path)));
        }
    }
    Ok(())
}

pub fn partial_dir(root: &Path, peer: &EndpointId, id: &TransferId) -> PathBuf {
    root.join(PARTIAL_DIR).join(format!("{}-{}", &peer.to_string()[..16], hex(id)))
}

async fn remove_partial(root: &Path, peer: &EndpointId, id: &TransferId) {
    let _ = tokio::fs::remove_dir_all(partial_dir(root, peer, id)).await;
    let _ = tokio::fs::remove_dir(root.join(PARTIAL_DIR)).await; // only if empty
}

/// Hides the in-progress folder in Windows Explorer (dot-folders are
/// already hidden on macOS and Linux).
fn hide_dir(_path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("attrib").arg("+h").arg(_path).creation_flags(CREATE_NO_WINDOW).status();
    }
}

fn same_file(a: &Entry, b: &Entry) -> bool {
    a.path == b.path && a.kind == b.kind && a.mtime == b.mtime
}

/// Returns resume offsets. Files left over from an earlier attempt of this
/// transfer are kept if they're unchanged (same path, size and time) —
/// even when other files in the selection changed.
async fn prepare_partial(pdir: &Path, entries: &[Entry]) -> Result<Vec<u64>> {
    let manifest = pdir.join("manifest");
    let previous: Option<Vec<Entry>> =
        tokio::fs::read(&manifest).await.ok().and_then(|b| postcard::from_bytes(&b).ok());
    let part = |i: usize| pdir.join(format!("{i}.part"));
    let size_of = |p: PathBuf| async move { tokio::fs::metadata(p).await.map(|m| m.len()).unwrap_or(0) };

    match previous {
        Some(prev) if prev == entries => {
            let mut offsets = Vec::with_capacity(entries.len());
            for (i, e) in entries.iter().enumerate() {
                offsets.push(if e.is_dir() { 0 } else { size_of(part(i)).await.min(e.size()) });
            }
            Ok(offsets)
        }
        Some(prev) => {
            // Keep unchanged files' partial data, renumbered to the new order.
            let old: HashMap<&str, (usize, &Entry)> =
                prev.iter().enumerate().filter(|(_, e)| !e.is_dir()).map(|(i, e)| (e.path.as_str(), (i, e))).collect();
            let mut keep = Vec::new();
            for (i, e) in entries.iter().enumerate().filter(|(_, e)| !e.is_dir()) {
                if let Some((j, pe)) = old.get(e.path.as_str()) {
                    if same_file(e, pe) && tokio::fs::rename(part(*j), pdir.join(format!("{i}.keep"))).await.is_ok() {
                        keep.push(i);
                    }
                }
            }
            let mut dir = tokio::fs::read_dir(pdir).await?;
            while let Some(f) = dir.next_entry().await? {
                if f.path().extension().is_some_and(|x| x == "part") {
                    let _ = tokio::fs::remove_file(f.path()).await;
                }
            }
            let mut offsets = vec![0; entries.len()];
            for i in keep {
                tokio::fs::rename(pdir.join(format!("{i}.keep")), part(i)).await?;
                offsets[i] = size_of(part(i)).await.min(entries[i].size());
            }
            write_synced(&manifest, &postcard::to_allocvec(entries)?).await?;
            Ok(offsets)
        }
        None => {
            match tokio::fs::remove_dir_all(pdir).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).context("clearing old partial files"),
            }
            tokio::fs::create_dir_all(pdir).await.context("creating the partial-files folder")?;
            write_synced(&manifest, &postcard::to_allocvec(entries)?).await?;
            Ok(vec![0; entries.len()])
        }
    }
}

async fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = tokio::fs::File::create(path).await?;
    f.write_all(bytes).await?;
    f.sync_all().await?;
    Ok(())
}

/// Reads one data stream; returns how many files it completed.
async fn recv_stream(state: Arc<RecvState>, mut uni: RecvStream) -> Result<usize> {
    let mut count = 0;
    while let Some(h) = wire::read_frame_max::<FileHeader>(&mut uni, 64).await? {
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
        // What this app already checked of the part, if the file is just as
        // the earlier attempt left it (looked at before opening it).
        let key = hashmemo::Key { peer: state.peer, id: state.id, index: i as u32, sending: false };
        let resume = if h.offset > 0 { state.shared.memo.resume(key, h.offset, Stamp::of(&part)) } else { None };
        let mut f = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)
            .await
            .with_context(|| format!("opening {}", part.display()))?;
        low_io_priority(&f);
        f.set_len(h.offset).await?;
        let (from, mut hasher) = resume.unwrap_or_else(|| (0, blake3::Hasher::new()));
        let mut keep = SaveOnExit::new(&state.shared.memo, key, &part);
        // Keep the starting point, in case this attempt ends while hashing.
        keep.notes.note(from, &hasher);
        if h.offset > from {
            state.shared.memo.note_reread(h.offset - from);
            hasher = hash_range(part.clone(), hasher, from, h.offset)
                .await
                .with_context(|| format!("reading {}", part.display()))?
                .ok_or_else(|| anyhow!("partial file shrank"))?;
        }
        keep.notes.note(h.offset, &hasher);
        f.seek(SeekFrom::Start(h.offset)).await?;
        let mut w = BufWriter::with_capacity(CHUNK, f);
        let mut left = h.len;
        let (mut pos, mut noted) = (h.offset, h.offset);
        let copied: Result<()> = async {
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
                pos += chunk.len() as u64;
                if pos - noted >= hashmemo::EVERY {
                    // Noted only once the bytes are in the file.
                    w.flush().await?;
                    keep.notes.note(pos, &hasher);
                    noted = pos;
                }
            }
            Ok(())
        }
        .await;
        // Also when the connection dropped: a write still under way must
        // land before `keep` records the file's size and time, or the file
        // looks changed on resume and is read again in full.
        let flushed = w.flush().await;
        copied?;
        flushed?;
        keep.notes.note(size, &hasher);
        let mut expected = [0u8; 32];
        uni.read_exact(&mut expected).await.context("reading file checksum")?;
        if *hasher.finalize().as_bytes() != expected {
            drop(w);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(failed(format!("\"{}\" was corrupted in transit — try again", entry.path)));
        }
        // On disk before we report success (see SYNC_LARGE_FILE).
        if size >= SYNC_LARGE_FILE || state.sync_all_files {
            w.into_inner().sync_all().await?;
        }
        count += 1;
    }
    Ok(count)
}

/// Serializes the "pick a free name, then rename" step across concurrent
/// transfers so two transfers can never claim the same final name.
static FINALIZE: Mutex<()> = Mutex::new(());

/// Moves verified files from the partial folder into the download folder.
/// Top-level names that already exist get " (1)", " (2)", … appended.
/// Never overwrites anything. Returns the final top-level paths.
fn finalize(root: &Path, pdir: &Path, entries: &[Entry]) -> Result<Vec<PathBuf>> {
    let _g = FINALIZE.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    let mut mapping: HashMap<&str, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut tops = Vec::new();
    let mut mark_failed = None;
    for e in entries {
        let top = e.path.split('/').next().expect("validated");
        if !mapping.contains_key(top) {
            let is_dir = e.is_dir() || e.path.contains('/');
            let name = unique_name(root, top, is_dir, &mut taken)?;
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
            EntryKind::Dir => {
                std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
            }
            EntryKind::File { .. } => {
                let parent = dest.parent().expect("inside root").to_path_buf();
                std::fs::create_dir_all(&parent).with_context(|| format!("creating {}", parent.display()))?;
                // Two names can still mean the same file on some file
                // systems; never let one replace another.
                if std::fs::symlink_metadata(&dest).is_ok() {
                    bail!("two received items would both be saved as {}", dest.display());
                }
                std::fs::rename(pdir.join(format!("{i}.part")), &dest)
                    .with_context(|| format!("saving {}", dest.display()))?;
                // Mark it like a download, before setting its time (writing
                // the Windows stream changes it). Only finished files.
                // Failures are reported once per transfer.
                if let Err(err) = crate::quarantine::mark(&dest) {
                    mark_failed.get_or_insert_with(|| format!("{}: {err}", dest.display()));
                }
                apply_metadata(&dest, e);
            }
        }
    }
    // Make the new top-level names durable before we report success (a
    // bounded number of folders: each one costs a disk flush).
    sync_dirs(tops.iter().take(16).chain(std::iter::once(&root.to_path_buf())));
    // Folder times last (adding files changes them), deepest first.
    for e in entries.iter().rev().filter(|e| e.is_dir()) {
        if let Ok(dest) = dest_of(e) {
            apply_metadata(&dest, e);
        }
    }
    if let Some(err) = mark_failed {
        warn!("couldn't mark received files as downloaded (the drive may not support it): {err}");
    }
    if let Err(e) = std::fs::remove_dir_all(pdir) {
        warn!("couldn't remove {}: {e}", pdir.display());
    }
    if let Some(partials) = pdir.parent() {
        let _ = std::fs::remove_dir(partials); // only if empty
    }
    Ok(tops)
}

fn sync_dirs<'a>(_dirs: impl Iterator<Item = &'a PathBuf>) {
    #[cfg(unix)]
    for d in _dirs {
        if let Ok(f) = std::fs::File::open(d) {
            let _ = f.sync_all();
        }
    }
}

/// Sets the modification time of a file or folder. Newer Rust marks
/// `filetime`'s function deprecated; it still works, including for folders
/// on Windows, so it is kept behind this one wrapper.
#[allow(deprecated)]
pub fn set_mtime(path: &Path, time: filetime::FileTime) -> std::io::Result<()> {
    filetime::set_file_mtime(path, time)
}

fn apply_metadata(path: &Path, e: &Entry) {
    // Only plausible times: out-of-range values could overflow the OS time
    // type (e.g. on Windows).
    if let Some(t) = e.mtime.filter(|t| (0..=MAX_MTIME).contains(t)) {
        let _ = set_mtime(path, filetime::FileTime::from_unix_time(t, 0));
    }
    #[cfg(unix)]
    if e.executable {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path) {
            if m.is_file() {
                let mut p = m.permissions();
                // Execute where read is allowed; never setuid.
                let mode = p.mode() & 0o777;
                p.set_mode(mode | ((mode & 0o444) >> 2));
                let _ = std::fs::set_permissions(path, p);
            }
        }
    }
}

fn split_ext(name: &str, is_dir: bool) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(pos) if !is_dir && pos > 0 => (&name[..pos], Some(&name[pos + 1..])),
        _ => (name, None),
    }
}

/// `stem (n).ext`, shortening the stem so the name stays within 255 bytes.
fn numbered(stem: &str, ext: Option<&str>, n: u32) -> String {
    let suffix = format!(" ({n})");
    // A very long "extension" is really part of the name: number the end.
    let joined;
    let (stem, ext) = match ext {
        Some(e) if e.len() > 32 => {
            joined = format!("{stem}.{e}");
            (joined.as_str(), None)
        }
        _ => (stem, ext),
    };
    let ext_len = ext.map_or(0, |e| e.len() + 1);
    let mut stem = stem.to_string();
    while stem.len() + suffix.len() + ext_len > 255 && stem.pop().is_some() {}
    match ext {
        Some(ext) => format!("{stem}{suffix}.{ext}"),
        None => format!("{stem}{suffix}"),
    }
}

/// `name`, or `name (1)`, `name (2)`… — first one free in `root`.
pub fn unique_name(root: &Path, name: &str, is_dir: bool, taken: &mut HashSet<String>) -> Result<String> {
    let (stem, ext) = split_ext(name, is_dir);
    let mut candidate = name.to_string();
    let mut n = 1;
    let mut errors = 0;
    loop {
        // Anything but "doesn't exist" counts as taken.
        let missing = match std::fs::symlink_metadata(root.join(&candidate)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                // The same error for every name (name too long for this
                // file system, a vanished network drive…): give up.
                errors += 1;
                if errors >= 20 {
                    bail!("can't check names in {}: {e}", root.display());
                }
                false
            }
            Ok(_) => false,
        };
        if missing && !taken.contains(&sanitize::collision_key(&candidate)) && candidate != PARTIAL_DIR {
            break;
        }
        if n > 100_000 {
            bail!("no free name for {name:?} in {}", root.display());
        }
        candidate = numbered(stem, ext, n);
        n += 1;
    }
    taken.insert(sanitize::collision_key(&candidate));
    Ok(candidate)
}

/// Deletes partial downloads untouched for 2 days. Only touches folders
/// Sharere itself created (named `<peer>-<transfer id>`), never the ones in
/// `in_use`, and judges age by the newest file inside.
pub fn cleanup_stale_partials(download_dir: &Path, in_use: &HashSet<String>) {
    remove_partials(download_dir, in_use, Some(Duration::from_secs(2 * 24 * 3600)));
}

/// Deletes every partial download, however new (Sharere is being removed,
/// so nothing will resume them).
pub fn remove_all_partials(download_dir: &Path) {
    remove_partials(download_dir, &HashSet::new(), None);
}

fn remove_partials(download_dir: &Path, in_use: &HashSet<String>, older_than: Option<Duration>) {
    let Ok(dir) = std::fs::read_dir(download_dir.join(PARTIAL_DIR)) else { return };
    for e in dir.flatten() {
        let name = e.file_name();
        let ours = name.to_str().is_some_and(|n| {
            let b = n.as_bytes();
            b.len() == 16 + 1 + 32 && b[16] == b'-' && n.chars().filter(|c| *c != '-').all(|c| c.is_ascii_hexdigit())
        });
        if !ours || name.to_str().is_some_and(|n| in_use.contains(n)) {
            continue;
        }
        let age = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        let mut newest = age(&e.path());
        for f in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
            if let Some(a) = age(&f.path()) {
                newest = Some(newest.map_or(a, |n| n.min(a)));
            }
        }
        if older_than.is_none_or(|max| newest.is_some_and(|a| a > max)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let _ = std::fs::remove_dir(download_dir.join(PARTIAL_DIR)); // only if empty
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The receiver keeps what arrived and waits for the sender when the
    /// QUIC library ends the connection, instead of calling it failed.
    #[test]
    fn a_connection_the_library_gave_up_on_can_be_resumed() {
        use iroh::endpoint::{TransportError, TransportErrorCode};
        let gaps = TransportError::new(TransportErrorCode::INTERNAL_ERROR, "too many gaps in stream buffer".into());
        assert!(resumable(ConnectionError::TransportError(gaps)));
        assert!(resumable(ConnectionError::TimedOut));
        assert!(!resumable(ConnectionError::LocallyClosed), "stopped on purpose here");
    }

    #[test]
    fn who_gets_asked() {
        // (global setting, device accepted without asking) -> asks
        assert!(!must_ask(AcceptMode::Auto, true));
        assert!(must_ask(AcceptMode::Auto, false));
        assert!(must_ask(AcceptMode::Ask, true), "asking for every device wins");
        assert!(must_ask(AcceptMode::Ask, false));
    }

    #[test]
    fn unique_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();
        std::fs::create_dir(dir.path().join("Docs")).unwrap();
        let mut taken = HashSet::new();
        assert_eq!(unique_name(dir.path(), "a.txt", false, &mut taken).unwrap(), "a (1).txt");
        assert_eq!(unique_name(dir.path(), "Docs", true, &mut taken).unwrap(), "Docs (1)");
        assert_eq!(unique_name(dir.path(), "new.tar.gz", false, &mut taken).unwrap(), "new.tar.gz");
        assert_eq!(unique_name(dir.path(), "NEW.tar.gz", false, &mut taken).unwrap(), "NEW.tar (1).gz");
        assert_eq!(unique_name(dir.path(), ".bashrc", false, &mut taken).unwrap(), ".bashrc");
        assert_eq!(unique_name(dir.path(), PARTIAL_DIR, true, &mut taken).unwrap(), ".partial (1)");
    }

    #[test]
    fn numbered_names_stay_within_255_bytes() {
        let long = "é".repeat(126); // 252 bytes
        let n = numbered(&long, Some("mp4"), 12);
        assert!(n.len() <= 255, "{}", n.len());
        assert!(n.ends_with(" (12).mp4"));
    }

    /// Regression (review 2): a name whose part after the last dot is very
    /// long made numbering loop forever while holding the save lock.
    #[test]
    fn numbering_always_ends() {
        let n = numbered("ab", Some(&"x".repeat(252)), 1);
        assert!(n.len() <= 255 && n.ends_with(" (1)"), "{n}");
        let dir = tempfile::tempdir().unwrap();
        let name = format!("ab.{}", "x".repeat(252));
        std::fs::write(dir.path().join(&name), b"").unwrap();
        let got = unique_name(dir.path(), &name, false, &mut HashSet::new()).unwrap();
        assert!(got.ends_with(" (1)") && got.len() <= 255, "{got}");
        // A folder that can't be checked at all (here: it is a file) is an
        // error, not an endless search. (Windows reports a path through a
        // file as "not found", so this case can't be built there.)
        #[cfg(unix)]
        {
            let file = dir.path().join(&name);
            assert!(unique_name(&file, "x.txt", false, &mut HashSet::new()).is_err());
        }
    }

    #[test]
    fn stale_cleanup_only_touches_our_folders() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(PARTIAL_DIR);
        std::fs::create_dir_all(p.join("my-own-folder")).unwrap();
        let ours = p.join(format!("{}-{}", "a".repeat(16), "b".repeat(32)));
        std::fs::create_dir_all(&ours).unwrap();
        let old = filetime::FileTime::from_unix_time(1_000_000, 0);
        set_mtime(&ours, old).unwrap();
        set_mtime(&p.join("my-own-folder"), old).unwrap();
        cleanup_stale_partials(dir.path(), &HashSet::new());
        assert!(!ours.exists());
        assert!(p.join("my-own-folder").exists());
    }

    #[test]
    fn removing_sharere_removes_even_new_partials_but_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(PARTIAL_DIR);
        let ours = p.join(format!("{}-{}", "a".repeat(16), "b".repeat(32)));
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::write(ours.join("0.part"), b"x").unwrap();
        std::fs::create_dir_all(p.join("my-own-folder")).unwrap();
        std::fs::write(dir.path().join("received.txt"), b"x").unwrap();
        remove_all_partials(dir.path());
        assert!(!ours.exists());
        assert!(p.join("my-own-folder").exists() && dir.path().join("received.txt").exists());
    }

    /// Regression (review 2): the hourly sweep judged age by the folder's
    /// own date, so it could delete a transfer that was being resumed.
    #[test]
    fn stale_cleanup_spares_folders_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(PARTIAL_DIR);
        let old = filetime::FileTime::from_unix_time(1_000_000, 0);
        let folder = |c: &str| {
            let f = p.join(format!("{}-{}", c.repeat(16), "b".repeat(32)));
            std::fs::create_dir_all(&f).unwrap();
            f
        };
        // Old folder, but a file inside was written just now.
        let written = folder("a");
        std::fs::write(written.join("0.part"), b"new data").unwrap();
        set_mtime(&written, old).unwrap();
        // Old folder of a transfer that is running right now.
        let running = folder("c");
        set_mtime(&running, old).unwrap();
        let in_use: HashSet<String> = [running.file_name().unwrap().to_str().unwrap().to_string()].into();
        cleanup_stale_partials(dir.path(), &in_use);
        assert!(written.exists() && running.exists());
    }

    #[test]
    fn collect_skips_what_it_cannot_send() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Stuff");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("ok.txt"), b"x").unwrap();
        // Storable on every OS, but disguises its extension.
        std::fs::write(root.join("sub").join("invoice\u{202E}fdp.exe"), b"x").unwrap();
        // Windows can't even create these (review 2: the test failed there).
        #[cfg(unix)]
        {
            std::fs::write(root.join("Icon\r"), b"x").unwrap(); // macOS custom-icon file
            std::fs::write(root.join("sub").join("trailing."), b"x").unwrap();
            std::os::unix::fs::symlink("ok.txt", root.join("link")).unwrap();
        }
        let sel = collect(std::slice::from_ref(&root)).unwrap();
        let paths: Vec<_> = sel.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["Stuff", "Stuff/ok.txt", "Stuff/sub"]);
        let expected = if cfg!(unix) { 4 } else { 1 };
        assert_eq!(sel.skipped.len(), expected, "{:?}", sel.skipped);
    }

    #[test]
    fn collect_numbers_duplicate_top_level_names() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["one", "two"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
            std::fs::write(dir.path().join(d).join("README.md"), d).unwrap();
        }
        let sel = collect(&[dir.path().join("one/README.md"), dir.path().join("two/README.md")]).unwrap();
        let paths: Vec<_> = sel.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["README.md", "README (1).md"]);
    }

    /// Regression (review #9/#41): a selection too big for one offer used to
    /// fail only after the data was sent. It is now refused up front.
    #[test]
    fn oversized_offers_are_refused_before_sending() {
        let file = |path: String| Entry { path, kind: EntryKind::File { size: 1 }, mtime: None, executable: false };
        let many: Vec<Entry> = (0..=MAX_ENTRIES).map(|i| file(format!("d/{i}"))).collect();
        assert!(check_offer_size(&many).is_err());
        assert!(check_offer_size(&many[..1000]).is_ok());
        // Few entries, but long paths that don't fit one message.
        let long: Vec<Entry> = (0..80_000).map(|i| file(format!("{}/{i}", "x".repeat(240)))).collect();
        let err = check_offer_size(&long).unwrap_err();
        assert!(format!("{err:#}").contains("smaller parts"), "{err:#}");
    }

    /// Regression (review #53): text from the other device is shown in a
    /// terminal by the CLI, so control and direction characters are removed.
    #[test]
    fn peer_text_is_cleaned() {
        assert_eq!(clean_text("ok\u{1b}[2J\u{1b}]0;title\u{7}\r done"), "ok[2J]0;title done");
        assert_eq!(clean_text("a\u{202E}fdp.exe\u{200B}"), "afdp.exe");
        assert_eq!(clean_text("line1\nline2\tx"), "line1\nline2\tx");
        assert_eq!(clean_text(&"é".repeat(1000)).chars().count(), 500);
    }

    /// Regression (review #49): the name of a picked "." or drive root.
    #[test]
    fn picked_dot_and_roots_get_a_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Holiday")).unwrap();
        assert_eq!(top_name(&dir.path().join("Holiday/.")).unwrap(), "Holiday");
        let name = dir.path().canonicalize().unwrap().file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(top_name(&dir.path().join("Holiday/..")).unwrap(), name);
        #[cfg(unix)]
        assert_eq!(top_name(Path::new("/")).unwrap(), "Drive");
    }
}
