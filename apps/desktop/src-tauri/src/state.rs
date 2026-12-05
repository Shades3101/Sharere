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
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    restart: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            node: tokio::sync::RwLock::new(None),
            forwarders: Mutex::new(Vec::new()),
            restart: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn node(&self) -> Result<Node, String> {
        self.node.read().await.clone().ok_or_else(|| "Sharere is still starting — try again in a moment.".to_string())
    }

    pub fn settings(&self) -> Settings {
        Settings::load(&self.data_dir)
    }
}

/// (Re)starts the node with the current settings.
pub async fn start_node(app: &AppHandle) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    let _g = state.restart.lock().await;
    if let Some(old) = state.node.write().await.take() {
        old.shutdown().await;
    }
    for h in state.forwarders.lock().unwrap().drain(..) {
        h.abort();
    }
    let settings = state.settings();
    let node = Node::start(settings.to_config(state.data_dir.clone())).await?;
    *state.node.write().await = Some(node.clone());
    let handles = vec![
        tauri::async_runtime::spawn(forward_events(app.clone(), node.clone())),
        tauri::async_runtime::spawn(forward_devices(app.clone(), node.clone())),
    ];
    state.forwarders.lock().unwrap().extend(handles);
    let _ = app.emit("sharere://ready", ());
    Ok(())
}

pub fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        tracing::debug!("notification failed: {e}");
    }
}

pub fn describe(t: &TransferInfo) -> String {
    match (t.names.as_slice(), t.files) {
        (_, 0) if t.has_text => "a message".into(),
        ([one], 1) => format!("\"{one}\""),
        _ if t.files == 1 => "1 file".into(),
        _ => format!("{} files", t.files),
    }
}

async fn forward_events(app: AppHandle, node: Node) {
    let mut rx = node.events();
    let mut transfers: HashMap<String, TransferInfo> = HashMap::new();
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
            Event::TextReceived { from_name, text, .. } => {
                let copied = app.clipboard().write_text(text.clone()).is_ok();
                let body = if copied { "Copied to your clipboard" } else { "Open Sharere to see it" };
                notify(&app, &format!("Text from {from_name}"), body);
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
