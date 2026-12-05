// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod state;
mod tray;

use tauri::{Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;

use crate::state::{show_window, start_node, AppState};

/// Passed by the login item so the app starts in the tray.
const HIDDEN_ARG: &str = "--hidden";

/// File paths given on the command line ("Send with Sharere").
fn path_args(args: &[String]) -> Vec<String> {
    args.iter().skip(1).filter(|a| !a.starts_with("--") && std::path::Path::new(a).exists()).cloned().collect()
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sharere_desktop=info,sharere_core=info".into()),
        )
        .init();

    let data_dir = std::env::var_os("SHARERE_DATA_DIR").map(Into::into).unwrap_or_else(sharere_core::default_data_dir);

    tauri::Builder::default()
        // Must be first: a second launch hands its arguments to the running app.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            show_window(app);
            let paths = path_args(&argv);
            if !paths.is_empty() {
                let _ = app.emit("sharere://send-request", paths);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args([HIDDEN_ARG])
                .macos_launcher(MacosLauncher::LaunchAgent)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::new(data_dir))
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_devices,
            commands::pair,
            commands::confirm_pair,
            commands::forget,
            commands::send_paths,
            commands::pick,
            commands::send_clipboard,
            commands::respond,
            commands::cancel,
            commands::reveal,
            commands::open_downloads,
            commands::choose_folder,
            commands::save_settings,
            commands::set_autostart,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            debug_assert!(commands::managed(&handle));
            tray::create(&handle)?;
            let args: Vec<String> = std::env::args().collect();
            if args.iter().any(|a| a == HIDDEN_ARG) {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            let initial = path_args(&args);
            tauri::async_runtime::spawn(async move {
                if let Err(e) = start_node(&handle).await {
                    tracing::error!("couldn't start Sharere: {e:#}");
                    let _ = handle.emit("sharere://fatal", format!("{e:#}"));
                    return;
                }
                if !initial.is_empty() {
                    let _ = handle.emit("sharere://send-request", initial);
                }
            });
            Ok(())
        })
        // Closing the window keeps Sharere running in the tray.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Sharere");
}
