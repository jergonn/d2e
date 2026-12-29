//! Tauri 2 desktop host for 3D2Everything.
//!
//! During setup the host resolves the projects root (the OS Documents folder
//! joined with `3D2Everything`, or the `D2E_PROJECTS_ROOT` override used by
//! tests), the per-user app data directory (`session.json` and the legacy
//! `workspace.json` that is migrated once) and manages the resulting
//! [`state::AppState`]. It also starts the loopback-only local automation API
//! ([`automation`]) that the external DSH plugin uses to drive the running
//! app; its discovery file and bearer token never reach the webview. The host
//! registers the dialog plugin only so one host-owned command can open the
//! native projects-root folder picker; the webview still gets IPC plus the
//! core defaults and no filesystem, shell, dialog or HTTP permissions.

mod automation;
mod commands;
mod error;
mod projects_root;
mod sculta_bin;
mod state;

use state::AppState;
use std::path::PathBuf;
use std::time::Duration;
use tauri::{Emitter, Manager};

/// File name of the former in-app AI settings store. The file held the
/// removed d2e model-provider API key, so startup deletes it best-effort and
/// never reads it back.
const LEGACY_AI_SETTINGS_FILE_NAME: &str = "ai-settings.json";

/// If the webview never reports its first painted frame, show the main window
/// anyway after this delay so a frontend error cannot leave the app invisible.
const WINDOW_REVEAL_FALLBACK: Duration = Duration::from_secs(6);

/// Projects root used when neither `D2E_PROJECTS_ROOT` nor a saved UI
/// selection is available.
fn default_projects_root(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(app
        .path()
        .document_dir()?
        .join(d2e_core::DEFAULT_PROJECTS_DIR_NAME))
}

/// Build and run the desktop application.
///
/// Startup failures (app data directory, workspace IO, plugin registration or
/// runtime errors) are reported on stderr and end the process with a non-zero
/// exit code; the host does not panic on them.
pub fn run() {
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| -> Result<(), Box<dyn std::error::Error>> {
            let data_dir = app.path().app_data_dir()?;
            let workspace_path = data_dir.join(d2e_core::WORKSPACE_FILE_NAME);
            let session_path = data_dir.join(d2e_core::SESSION_FILE_NAME);
            // Best effort: the removed AI settings store wrote the d2e API key
            // to this file. Delete it on startup so no stale credential remains
            // on disk; a failure to delete is reported and never blocks startup.
            let legacy_ai_settings_path = data_dir.join(LEGACY_AI_SETTINGS_FILE_NAME);
            if legacy_ai_settings_path.is_file() {
                if let Err(error) = std::fs::remove_file(&legacy_ai_settings_path) {
                    eprintln!(
                        "3D2Everything: could not remove the legacy AI settings file {}: {error}",
                        legacy_ai_settings_path.display()
                    );
                }
            }
            // Root precedence: explicit environment override, then the last
            // location selected in the UI, then <Documents>/3D2Everything.
            let env_root =
                std::env::var_os("D2E_PROJECTS_ROOT").filter(|value| !value.is_empty());
            let saved_root = if env_root.is_none() {
                projects_root::load(&data_dir)
            } else {
                None
            };
            let default_root = default_projects_root(app)?;
            let preferred_root = env_root
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| saved_root.clone())
                .unwrap_or_else(|| default_root.clone());
            let (state, warning) = match AppState::bootstrap(
                &preferred_root,
                &session_path,
                &workspace_path,
            ) {
                Ok(opened) => opened,
                Err(error)
                    if env_root.is_none()
                        && saved_root.is_some()
                        && preferred_root != default_root =>
                {
                    // A saved location (for example a removed drive) is only a
                    // preference. Never let it prevent the application from
                    // starting; fall back to the default root for this run.
                    eprintln!(
                        "3D2Everything: could not open saved projects root {}: {error}; falling back to {}",
                        preferred_root.display(),
                        default_root.display()
                    );
                    AppState::bootstrap(&default_root, &session_path, &workspace_path)?
                }
                Err(error) => return Err(error.into()),
            };
            // Best effort: without a resource directory the resolver still
            // checks D2E_SCULTA_BIN, the executable directory and the dev
            // `.tools` fallback.
            let state = match app.path().resource_dir() {
                Ok(resource_dir) => state.with_sculta_resource_dir(resource_dir),
                Err(_) => state,
            };
            if let Some(warning) = warning {
                eprintln!("3D2Everything: {}", warning.message);
            }
            app.manage(state.clone());
            // The automation API is optional infrastructure: a failure to bind
            // or publish its discovery file is logged and never stops the GUI.
            // State-changing DSH calls emit one Tauri event so the embedded
            // workbench refreshes its snapshot and viewport without polling the
            // entire workspace.
            let notifier: automation::ChangeNotifier = std::sync::Arc::new({
                let handle = app.handle().clone();
                move || {
                    let _ = handle.emit("d2e:workspace-changed", ());
                }
            });
            match automation::start_from_env(state, &data_dir, Some(notifier)) {
                Ok(server) => {
                    eprintln!(
                        "3D2Everything: local automation API listening on 127.0.0.1:{} (discovery file: {})",
                        server.port(),
                        server.discovery_path().display()
                    );
                    app.manage(server);
                }
                Err(error) => {
                    eprintln!("3D2Everything: local automation API failed to start: {error}");
                }
            }
            // The window is created hidden (`visible: false`) and normally
            // revealed by the frontend's `reveal_main_window` call after its
            // first paint. This best-effort timer guarantees a visible window
            // even if the page fails before reaching that call.
            let fallback_handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(WINDOW_REVEAL_FALLBACK);
                if let Some(window) = fallback_handle.get_webview_window("main") {
                    if !window.is_visible().unwrap_or(false) {
                        eprintln!(
                            "3D2Everything: frontend did not reveal the main window in time; showing the fallback window"
                        );
                        let _ = window.show();
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            commands::reveal_main_window,
            commands::refresh_workspace,
            commands::undo,
            commands::redo,
            commands::create_project,
            commands::create_project_from_template,
            commands::pick_projects_root,
            commands::pick_export_folder,
            commands::set_projects_root,
            commands::switch_project,
            commands::create_part,
            commands::create_assembly,
            commands::create_project_folder,
            commands::rename_project_entry,
            commands::delete_project_entry,
            commands::rename_part,
            commands::delete_part,
            commands::rename_assembly,
            commands::delete_assembly,
            commands::reveal_project_entry,
            commands::add_assembly_instance,
            commands::remove_assembly_instance,
            commands::set_instance_transform,
            commands::set_instance_fixed,
            commands::add_assembly_constraint,
            commands::remove_assembly_constraint,
            commands::load_part_script,
            commands::generate_part_geometry,
            commands::read_part_glb,
            commands::export_part_geometry,
            commands::export_project_bundle,
            commands::get_dsh_status,
        ])
        .run(tauri::generate_context!());

    if let Err(error) = result {
        eprintln!("3D2Everything: failed to start: {error}");
        std::process::exit(1);
    }
}
