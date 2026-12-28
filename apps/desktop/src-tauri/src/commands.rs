use crate::error::ApiError;
use crate::state::{AppState, DshStatus};
use d2e_core::{
    ConstraintKind, GeometryExport, PartGeometryView, Project, ProjectFileNode, ProjectTemplate,
};
use d2e_plugin_api::RegisteredPlugin;
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// Process information sourced from Tauri at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
}

/// Everything the frontend needs to render the workbench in one round trip.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub app: AppInfo,
    pub projects: Vec<Project>,
    pub active_project_id: String,
    pub projects_root: String,
    /// Real on-disk tree of the active project folder.
    pub files: Vec<ProjectFileNode>,
    /// Successful, single-solid, watertight geometries of the active project.
    pub geometries: Vec<PartGeometryView>,
    pub plugins: Vec<RegisteredPlugin>,
}

impl AppSnapshot {
    fn build(app: &AppHandle, state: &AppState, reload: bool) -> Result<Self, ApiError> {
        let package = app.package_info();
        let data = if reload {
            state.reload_workspace()?;
            state.snapshot_data()?
        } else {
            state.snapshot_data_cached()?
        };
        Ok(Self {
            app: AppInfo {
                name: package.name.clone(),
                version: package.version.to_string(),
            },
            projects: data.projects,
            active_project_id: data.active_project_id,
            projects_root: data.projects_root,
            files: data.files,
            geometries: data.geometries,
            plugins: data.plugins,
        })
    }
}

/// Persist the projects root chosen in the workbench. Failure is logged but
/// never turns an already-created project or completed root switch into an
/// error; the current session still uses the selected root.
fn remember_projects_root(app: &AppHandle, root: &Path) {
    match app.path().app_data_dir() {
        Ok(data_dir) => {
            if let Err(error) = crate::projects_root::save(&data_dir, root) {
                eprintln!(
                    "3D2Everything: could not persist the selected projects root {}: {error}",
                    root.display()
                );
            }
        }
        Err(error) => eprintln!(
            "3D2Everything: could not resolve the app data directory to persist the projects root: {error}"
        ),
    }
}

/// Return the snapshot already loaded during Tauri setup. Startup is instant
/// because the workspace is not scanned twice; `refresh_workspace` still
/// performs a full disk rescan.
#[tauri::command]
pub fn bootstrap(app: AppHandle, state: State<'_, AppState>) -> Result<AppSnapshot, ApiError> {
    AppSnapshot::build(&app, state.inner(), false)
}

/// Rescan the projects root from disk (so externally added, changed or
/// deleted files are picked up) and return the full UI snapshot.
#[tauri::command]
pub fn refresh_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, ApiError> {
    AppSnapshot::build(&app, state.inner(), true)
}

/// Restore the previous persisted workspace state and return the full UI
/// snapshot. Rejects with `undo_stack_empty` when there is no history.
#[tauri::command]
pub fn undo(app: AppHandle, state: State<'_, AppState>) -> Result<AppSnapshot, ApiError> {
    state.undo()?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Re-apply the workspace state undone by the last `undo` and return the full
/// UI snapshot. Rejects with `redo_stack_empty` when there is no redo history.
#[tauri::command]
pub fn redo(app: AppHandle, state: State<'_, AppState>) -> Result<AppSnapshot, ApiError> {
    state.redo()?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Create a persisted project, make it active and return the new snapshot.
#[tauri::command]
pub fn create_project(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.create_project(&name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Create a persisted project from a built-in template (`empty` or
/// `sampleAssembly`), make it active and return the new snapshot.
#[tauri::command]
pub fn create_project_from_template(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    template: ProjectTemplate,
    projects_root: Option<String>,
) -> Result<AppSnapshot, ApiError> {
    let changed_root = match projects_root {
        Some(root) => {
            state.create_project_from_template_in(&name, template, std::path::Path::new(&root))?
        }
        None => {
            state.create_project_from_template(&name, template)?;
            None
        }
    };
    if let Some(root) = changed_root {
        remember_projects_root(&app, &root);
    }
    AppSnapshot::build(&app, state.inner(), true)
}

/// Switch to another existing projects root (one that already contains at
/// least one valid project), persist the choice and return the new snapshot.
#[tauri::command]
pub fn set_projects_root(
    app: AppHandle,
    state: State<'_, AppState>,
    projects_root: String,
) -> Result<AppSnapshot, ApiError> {
    state.set_projects_root(Path::new(&projects_root))?;
    if let Ok(root) = state.projects_root() {
        remember_projects_root(&app, Path::new(&root));
    }
    AppSnapshot::build(&app, state.inner(), true)
}

/// Open the native folder picker for the projects root. Returns `None` when
/// the user cancels. Only this host-owned command can open a dialog; the
/// webview itself still has no dialog or filesystem permissions.
#[tauri::command]
pub async fn pick_projects_root(
    app: AppHandle,
    window: tauri::WebviewWindow,
    initial_dir: Option<String>,
) -> Result<Option<String>, ApiError> {
    let mut builder = app.dialog().file().set_title("选择项目根目录");
    if let Some(directory) = initial_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
    {
        builder = builder.set_directory(directory);
    }
    let picked = builder.set_parent(&window).blocking_pick_folder();
    Ok(picked
        .and_then(|file| file.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned()))
}

/// Switch the active persisted project and return the new snapshot.
#[tauri::command]
pub fn switch_project(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.switch_project(&project_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Add a persisted placeholder part to the active project and return the new
/// snapshot.
#[tauri::command]
pub fn create_part(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.create_part(&name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Add a persisted, empty placeholder assembly to the active project and
/// return the new snapshot.
#[tauri::command]
pub fn create_assembly(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.create_assembly(&name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Add a persisted instance of an existing part to an assembly of the active
/// project and return the new snapshot (including the solved transforms).
#[tauri::command]
pub fn add_assembly_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    part_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.add_assembly_instance(&assembly_id, &part_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Remove an instance (and every constraint that mentions it) and return the
/// new snapshot.
#[tauri::command]
pub fn remove_assembly_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    instance_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.remove_assembly_instance(&assembly_id, &instance_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Set an instance's translation and rotation quaternion (`[x, y, z, w]`),
/// re-solve and return the new snapshot.
#[tauri::command]
pub fn set_instance_transform(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    instance_id: String,
    translation: [f64; 3],
    rotation: [f64; 4],
) -> Result<AppSnapshot, ApiError> {
    state.set_instance_transform(&assembly_id, &instance_id, translation, rotation)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Toggle whether an instance is fixed, re-solve and return the new snapshot.
#[tauri::command]
pub fn set_instance_fixed(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    instance_id: String,
    fixed: bool,
) -> Result<AppSnapshot, ApiError> {
    state.set_instance_fixed(&assembly_id, &instance_id, fixed)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Add an anchor-based constraint, solve and return the new snapshot. On a
/// conflict or validation error the promise rejects with `{ code, message }`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn add_assembly_constraint(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    kind: ConstraintKind,
    a_instance_id: String,
    a_anchor_id: String,
    b_instance_id: String,
    b_anchor_id: String,
    offset: f64,
) -> Result<AppSnapshot, ApiError> {
    state.add_assembly_constraint(
        &assembly_id,
        kind,
        &a_instance_id,
        &a_anchor_id,
        &b_instance_id,
        &b_anchor_id,
        offset,
    )?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Remove a constraint (leaving transforms where they are) and return the new
/// snapshot.
#[tauri::command]
pub fn remove_assembly_constraint(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    constraint_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.remove_assembly_constraint(&assembly_id, &constraint_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Read the saved Sculta script of a part; empty string when it has none yet.
#[tauri::command]
pub fn load_part_script(state: State<'_, AppState>, part_id: String) -> Result<String, ApiError> {
    state.load_part_script(&part_id)
}

/// Validate and save the script, run the bundled Sculta engine and return the
/// full updated snapshot (including the new geometry view and scanned files).
/// A failed or invalid run rejects with a typed error while the edited script
/// stays saved and the previous geometry remains intact.
#[tauri::command]
pub async fn generate_part_geometry(
    app: AppHandle,
    state: State<'_, AppState>,
    part_id: String,
    script: String,
) -> Result<AppSnapshot, ApiError> {
    state.generate_part_geometry(part_id, script).await?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Raw GLB bytes of the part's current geometry view as a JSON number array.
/// Reads only project files (at most 64 MiB); never launches Sculta.
#[tauri::command]
pub fn read_part_glb(state: State<'_, AppState>, part_id: String) -> Result<Vec<u8>, ApiError> {
    state.read_part_glb(&part_id)
}

/// Export the saved `model.sculta` of a part as STL or 3MF into
/// `exports/<sanitized part name>.<ext>` and return
/// `{ format, path, relativePath, bytes }`.
#[tauri::command]
pub async fn export_part_geometry(
    state: State<'_, AppState>,
    part_id: String,
    format: String,
) -> Result<GeometryExport, ApiError> {
    state.export_part_geometry(part_id, format).await
}

/// Read-only DSH plugin presence for the UI connection indicator. `connected`
/// is true while the latest authenticated automation heartbeat is younger than
/// the shared presence TTL; `lastSeenAgoMs` is `null` when DSH has never been
/// seen.
#[tauri::command]
pub fn get_dsh_status(state: State<'_, AppState>) -> DshStatus {
    state.dsh_status()
}
