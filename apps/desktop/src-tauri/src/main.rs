// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clip;
mod commands;
mod journal;
mod logs;
mod lowmem;
mod remove;
#[cfg(target_os = "macos")]
mod services;
#[cfg(target_os = "linux")]
mod shell_menu;
mod state;
mod tray;
mod update;

use std::path::Path;

use tauri::{Emitter, Manager};

use crate::state::{show_window, start_node, AppState};

/// Passed by the login item so the app starts in the tray.
const HIDDEN_ARG: &str = "--hidden";

/// File paths given on the command line ("Send with Sharere"), resolved
/// against the folder the launch happened in.
fn path_args(args: &[String], cwd: &Path) -> Vec<String> {
    args.iter()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .map(|a| cwd.join(a))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Local paths of the files and folders macOS asked Sharere to open.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn file_paths(urls: &[tauri::Url]) -> Vec<String> {
    urls.iter()
        .filter_map(|u| u.to_file_path().ok())
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Queues paths for sending and tells the window (which may not be
/// listening yet — it also asks for them when it starts).
fn hand_over_paths(app: &tauri::AppHandle, paths: Vec<String>) {
    if !paths.is_empty() {
        app.state::<AppState>().add_pending_paths(paths);
        let _ = app.emit("sharere://send-request", ());
    }
}

fn main() {
    let data_dir = std::env::var_os("SHARERE_DATA_DIR").map(Into::into).unwrap_or_else(sharere_core::default_data_dir);
    // Kept until the app exits, or the last log lines would be lost.
    let _log_guard = logs::init(&data_dir);
    logs::record_crashes(&data_dir);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), os = std::env::consts::OS, "Sharere starting");

    let autostart = tauri_plugin_autostart::Builder::new().args([HIDDEN_ARG]);
    #[cfg(target_os = "macos")]
    let autostart = autostart.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);

    let app = tauri::Builder::default()
        // Must be first: a second launch hands its arguments to the running app.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            show_window(app);
            hand_over_paths(app, path_args(&argv, Path::new(&cwd)));
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(autostart.build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState::new(data_dir))
        .invoke_handler(tauri::generate_handler![
            commands::startup_status,
            commands::retry_start,
            commands::app_info,
            commands::list_devices,
            commands::pending_offers,
            commands::take_pending_paths,
            commands::take_pending_sends,
            commands::journal,
            commands::pair,
            commands::confirm_pair,
            commands::create_invite,
            commands::open_invite,
            commands::cancel_invite,
            commands::invite_device,
            commands::join_invite,
            commands::set_auto_accept,
            commands::forget,
            commands::send_paths,
            commands::pick,
            commands::send_clipboard,
            commands::clipboard_contents,
            commands::respond,
            commands::cancel,
            commands::reveal,
            commands::copy_text,
            commands::diagnostics,
            commands::check_update,
            commands::install_update,
            commands::open_logs,
            commands::open_downloads,
            commands::choose_folder,
            commands::save_settings,
            commands::set_autostart,
            commands::quit,
            commands::remove_app,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            debug_assert!(commands::managed(&handle));
            tray::create(&handle)?;
            // "Send with Sharere" in the file manager's right-click menu.
            #[cfg(target_os = "macos")]
            services::register(&handle);
            #[cfg(target_os = "linux")]
            shell_menu::install();
            let args: Vec<String> = std::env::args().collect();
            // Started at login: stay in the tray without creating the window.
            if !args.iter().any(|a| a == HIDDEN_ARG) {
                show_window(&handle);
            }
            let cwd = std::env::current_dir().unwrap_or_default();
            hand_over_paths(&handle, path_args(&args, &cwd));
            update::keep_up_to_date(handle.clone());
            tauri::async_runtime::spawn(async move {
                if let Err(e) = start_node(&handle).await {
                    tracing::error!("couldn't start Sharere: {e:#}");
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while starting Sharere");

    app.run(|_app, event| match event {
        // Closing the window destroys it, but Sharere keeps running in the
        // tray. (Quit and updates exit with a code, which is let through.)
        tauri::RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        // So a stopped Sharere can be told apart from a crashed one.
        tauri::RunEvent::Exit => tracing::info!("Sharere quitting"),
        // macOS: clicking the Dock icon (or opening the app again) brings
        // the window back.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => show_window(_app),
        // macOS: Finder's Open With > Sharere (or files dropped on the app
        // icon) hand the files over this way, also when it starts Sharere.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Opened { urls } => {
            show_window(_app);
            hand_over_paths(_app, file_paths(&urls));
        }
        // Windows: closing only hides the window. Building a new web view
        // takes seconds on a PC short of memory, so opening it again would
        // feel slow; a hidden one is kept small instead (see lowmem).
        #[cfg(windows)]
        tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::CloseRequested { api, .. }, .. }
            if label == "main" =>
        {
            use tauri::Manager;
            api.prevent_close();
            if let Some(w) = _app.get_webview_window("main") {
                let _ = w.hide();
            }
            lowmem::set_low(_app, true);
        }
        tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Focused(focused), .. } if label == "main" => {
            lowmem::set_low(_app, !focused)
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_files_become_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo one.jpg");
        std::fs::write(&file, b"x").unwrap();
        let urls = [
            tauri::Url::from_file_path(&file).unwrap(),
            tauri::Url::from_directory_path(dir.path()).unwrap(),
            tauri::Url::parse("https://example.com/a.txt").unwrap(),
            tauri::Url::from_file_path(dir.path().join("gone.txt")).unwrap(),
        ];
        let paths = file_paths(&urls);
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths[0].ends_with("photo one.jpg"), "spaces decoded: {paths:?}");
    }

    #[test]
    fn send_to_arguments_become_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        let args: Vec<String> = ["Sharere.exe", "a.txt", "--hidden", "missing.txt"].map(String::from).into();
        let paths = path_args(&args, dir.path());
        assert_eq!(paths, [dir.path().join("a.txt").to_string_lossy().into_owned()]);
    }
}
