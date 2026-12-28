//! Tauri 2 desktop host for 3D2Everything.
//!
//! During setup the host resolves the projects root (the OS Documents folder
//! joined with `3D2Everything`, or the `D2E_PROJECTS_ROOT` override used by
//! tests), the per-user app data directory (`session.json` and the legacy
//! `workspace.json` that is migrated once) and manages the resulting
//! [`state::AppState`]. It also starts the loopback-only local automation API
//! ([`automation`]) that the external DSH plugin uses to drive the running
//! app; its discovery file and bearer token never reach the webview. The host
//! registers no Tauri plugins, so the webview gets IPC plus the core defaults
//! and no filesystem, shell, dialog or HTTP permissions.

mod automation;
mod commands;
mod error;
mod sculta_bin;
mod state;

use state::AppState;
use tauri::{Emitter, Manager};

/// File name of the former in-app AI settings store. The file held the
/// removed d2e model-provider API key, so startup deletes it best-effort and
/// never reads it back.
const LEGACY_AI_SETTINGS_FILE_NAME: &str = "ai-settings.json";

/// Resolve the projects root: `D2E_PROJECTS_ROOT` when set and non-empty,
/// otherwise `<OS Documents>/3D2Everything`.
fn resolve_projects_root(
    app: &tauri::App,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    if let Some(root) = std::env::var_os("D2E_PROJECTS_ROOT").filter(|value| !value.is_empty()) {
        return Ok(std::path::PathBuf::from(root));
    }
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
            let projects_root = resolve_projects_root(app)?;
            let (state, warning) =
                AppState::bootstrap(&projects_root, &session_path, &workspace_path)?;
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
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            commands::refresh_workspace,
            commands::undo,
            commands::redo,
            commands::create_project,
            commands::create_project_from_template,
            commands::switch_project,
            commands::create_part,
            commands::create_assembly,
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
            commands::get_dsh_status,
        ])
        .run(tauri::generate_context!());

    if let Err(error) = result {
        eprintln!("3D2Everything: failed to start: {error}");
        std::process::exit(1);
    }
}
