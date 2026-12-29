//! App state: the running Sharere node and the tasks that forward its
//! events to the window, tray and OS notifications.

use std::{collections::HashMap, path::PathBuf, sync::Mutex};

use sharere_core::{Device, Direction, Event, Node, Settings, TransferInfo};
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::error::RecvError;

pub struct AppState {
    pub data_dir: PathBuf,
    node: tokio::sync::RwLock<Option<Node>>,
    /// Why the node couldn't start, shown in the window.
    start_error: Mutex<Option<String>>,
    /// Files handed to the app at launch ("Open with Sharere"), kept until
    /// the window asks for them.
    pending_paths: Mutex<Vec<String>>,
    /// Files picked in the tray's "Send files to ▸", until the window takes
    /// them: (device id, paths).
    pending_sends: Mutex<Vec<(String, Vec<String>)>>,
    /// What a newly opened window replays (see [`crate::journal`]).
    pub journal: Mutex<crate::journal::Journal>,
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    restart: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            node: tokio::sync::RwLock::new(None),
            start_error: Mutex::new(None),
            pending_paths: Mutex::new(Vec::new()),
            pending_sends: Mutex::new(Vec::new()),
            journal: Mutex::new(crate::journal::Journal::default()),
            forwarders: Mutex::new(Vec::new()),
            restart: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn node(&self) -> Result<Node, String> {
        if let Some(n) = self.node.read().await.clone() {
            return Ok(n);
        }
        Err(match self.start_error.lock().unwrap().clone() {
            Some(e) => format!("Sharere couldn't start: {e}"),
            None => "Sharere is still starting — try again in a moment.".to_string(),
        })
    }

    pub fn start_error(&self) -> Option<String> {
        self.start_error.lock().unwrap().clone()
    }

    pub fn settings(&self) -> Settings {
        Settings::load(&self.data_dir)
    }

    pub fn add_pending_paths(&self, paths: Vec<String>) {
        self.pending_paths.lock().unwrap().extend(paths);
    }

    pub fn take_pending_paths(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending_paths.lock().unwrap())
    }

    pub fn add_pending_send(&self, device: String, paths: Vec<String>) {
        self.pending_sends.lock().unwrap().push((device, paths));
    }

    pub fn take_pending_sends(&self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut *self.pending_sends.lock().unwrap())
    }
}

/// (Re)starts the node with the current settings.
pub async fn start_node(app: &AppHandle) -> anyhow::Result<()> {
    start(app, false).await
}

/// Starts the node unless it is already running (after a startup failure:
/// a second "Try again" must not restart the node the first one started).
pub async fn start_if_stopped(app: &AppHandle) -> anyhow::Result<()> {
    start(app, true).await
}

async fn start(app: &AppHandle, only_if_stopped: bool) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    let _g = state.restart.lock().await;
    if only_if_stopped && state.node.read().await.is_some() {
        return Ok(());
    }
    let restarting = state.node.read().await.is_some();
    // Stop the forwarders first: each holds a copy of the old node, and the
    // network port is only released once every copy is gone.
    for h in state.forwarders.lock().unwrap().drain(..) {
        h.abort();
    }
    if let Some(old) = state.node.write().await.take() {
        old.shutdown().await;
    }
    // Let the aborted tasks finish dropping their copies.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    if restarting {
        // Anything that was running on the old node has stopped.
        let _ = app.emit("sharere://restarted", ());
    }
    let settings = state.settings();
    let node = match Node::start(settings.to_config(state.data_dir.clone())).await {
        Ok(n) => n,
        Err(e) => {
            *state.start_error.lock().unwrap() = Some(format!("{e:#}"));
            let _ = app.emit("sharere://fatal", format!("{e:#}"));
            return Err(e);
        }
    };
    *state.start_error.lock().unwrap() = None;
    *state.node.write().await = Some(node.clone());
    let handles = vec![
        tauri::async_runtime::spawn(forward_events(app.clone(), node.clone())),
        tauri::async_runtime::spawn(forward_devices(app.clone(), node.clone())),
    ];
    state.forwarders.lock().unwrap().extend(handles);
    let _ = app.emit("sharere://ready", ());
    Ok(())
}

/// Stops the node for good (Sharere is being removed).
#[cfg(not(windows))]
pub async fn stop_node(state: &AppState) {
    let _g = state.restart.lock().await;
    for h in state.forwarders.lock().unwrap().drain(..) {
        h.abort();
    }
    if let Some(node) = state.node.write().await.take() {
        node.shutdown().await;
    }
}

/// Applies settings: name, folder and accept mode take effect at once;
/// visibility and "Send over the internet" need a restart of the network
/// side (the window warns first if transfers are running).
pub async fn apply_settings(app: &AppHandle, new: &Settings, old: &Settings) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    if new.visible != old.visible || new.internet != old.internet {
        return start_node(app).await;
    }
    if let Some(node) = state.node.read().await.clone() {
        let cfg = new.to_config(state.data_dir.clone());
        node.update_settings(cfg.device_name, cfg.download_dir, cfg.accept_mode);
    }
    Ok(())
}

/// Shows the window, creating it if it was closed. (On macOS and Linux
/// closing destroys it: the web view is most of the app's memory, and
/// Sharere spends most of its time in the tray. A new window rebuilds
/// itself from the journal. On Windows closing only hides it: see main.rs.)
pub fn show_window(app: &AppHandle) {
    let w = match app.get_webview_window("main") {
        Some(w) => w,
        None => {
            let built = app
                .config()
                .app
                .windows
                .iter()
                .find(|c| c.label == "main")
                .map(|c| tauri::WebviewWindowBuilder::from_config(app, c).and_then(|b| b.build()));
            match built {
                Some(Ok(w)) => w,
                Some(Err(e)) => return tracing::error!("couldn't open the window: {e}"),
                None => return tracing::error!("no window in the configuration"),
            }
        }
    };
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

/// Text shown in an OS notification. Some Linux notification servers
/// interpret markup, so peer-controlled text is escaped there.
fn plain(s: &str) -> String {
    if cfg!(target_os = "linux") {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    } else {
        s.to_string()
    }
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(plain(title)).body(plain(body)).show() {
        tracing::debug!("notification failed: {e}");
    }
}

pub fn describe(t: &TransferInfo) -> String {
    match (t.names.as_slice(), t.files, t.folders) {
        (_, 0, 0) if t.has_text => "a message".into(),
        ([one], 1, 0) => format!("\"{one}\""),
        ([one], 0, _) => format!("the folder \"{one}\""),
        ([one], _, _) => format!("\"{one}\" ({} files)", t.files),
        _ if t.files == 1 => "1 file".into(),
        _ => format!("{} files", t.files),
    }
}

/// Progress goes to the window at most this often per transfer (the core
/// reports up to 10 times a second): fewer redraws, the same look.
const WINDOW_PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether a progress update should go to the window now, given when the
/// last one for that transfer did. The last one (done == total) always goes.
fn progress_due(last: Option<std::time::Instant>, now: std::time::Instant, done: u64, total: u64) -> bool {
    done >= total || last.is_none_or(|l| now.duration_since(l) >= WINDOW_PROGRESS_EVERY)
}

async fn forward_events(app: AppHandle, node: Node) {
    let mut rx = node.events();
    let mut transfers: HashMap<String, TransferInfo> = HashMap::new();
    let mut progress_sent: HashMap<String, std::time::Instant> = HashMap::new();
    loop {
        let ev = match rx.recv().await {
            Ok(ev) => ev,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        match &ev {
            Event::Started { transfer } => {
                transfers.insert(transfer.id.clone(), transfer.clone());
            }
            Event::Incoming { transfer } => {
                show_window(&app);
                notify(
                    &app,
                    "Incoming files",
                    &format!("{} wants to send you {}", transfer.peer_name, describe(transfer)),
                );
            }
            Event::PairCode { peer_name, .. } => {
                show_window(&app);
                notify(&app, "Pairing request", &format!("Confirm the code shown for {peer_name}"));
            }
            Event::Completed { id, saved_to } => {
                if let Some(t) = transfers.remove(id) {
                    if t.direction == Direction::Receive && !saved_to.is_empty() {
                        notify(&app, "Files received", &format!("{} sent you {}", t.peer_name, describe(&t)));
                    }
                }
            }
            Event::TextReceived { id, from_name, text, .. } => {
                let copied = app.clipboard().write_text(text.clone()).is_ok();
                let body = if copied { "Copied to your clipboard" } else { "Open Sharere to see it" };
                notify(&app, &format!("Text from {from_name}"), body);
                let payload = serde_json::json!({ "id": id, "from": from_name, "text": text, "copied": copied });
                app.state::<AppState>().journal.lock().unwrap().record_text(id, payload.clone());
                if !copied {
                    show_window(&app);
                }
                let _ = app.emit("sharere://text", payload);
            }
            Event::Failed { id, error } => {
                if let Some(t) = transfers.remove(id) {
                    if t.direction == Direction::Receive {
                        notify(&app, "Transfer failed", &format!("From {}: {error}", t.peer_name));
                    }
                }
            }
            Event::Cancelled { id } | Event::Declined { id, .. } => {
                transfers.remove(id);
            }
            _ => {}
        }
        app.state::<AppState>().journal.lock().unwrap().record(&ev);
        match &ev {
            Event::Progress { id, done, total } => {
                let now = std::time::Instant::now();
                if !progress_due(progress_sent.get(id).copied(), now, *done, *total) {
                    continue;
                }
                progress_sent.insert(id.clone(), now);
            }
            Event::Completed { id, .. }
            | Event::Failed { id, .. }
            | Event::Cancelled { id }
            | Event::Declined { id, .. } => {
                progress_sent.remove(id);
            }
            _ => {}
        }
        let _ = app.emit("sharere://event", &ev);
    }
}

async fn forward_devices(app: AppHandle, node: Node) {
    let mut rx = node.devices();
    loop {
        let list: Vec<Device> = rx.borrow_and_update().values().cloned().collect();
        crate::tray::update(&app, &list);
        let _ = app.emit("sharere://devices", &list);
        if rx.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_reaches_the_window_four_times_a_second() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        assert!(progress_due(None, t0, 1, 10), "the first one");
        assert!(!progress_due(Some(t0), ms(100), 2, 10));
        assert!(progress_due(Some(t0), ms(250), 3, 10));
        assert!(progress_due(Some(t0), ms(10), 10, 10), "the last one, always");
    }
}
