use crate::error::ApiError;
use crate::state::{AppState, DshStatus};
use d2e_core::{
    ConstraintKind, GeometryExport, PartGeometryView, Project, ProjectExportResult,
    ProjectFileNode, ProjectTemplate,
};
use d2e_plugin_api::RegisteredPlugin;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

/// Shared native folder picker. Callers are host-owned commands only, so the
/// webview never receives direct dialog, filesystem or shell permissions.
fn pick_folder(
    app: &AppHandle,
    window: &tauri::WebviewWindow,
    title: &str,
    initial_dir: Option<PathBuf>,
) -> Option<String> {
    let mut builder = app.dialog().file().set_title(title);
    if let Some(directory) = initial_dir.filter(|path| path.is_dir()) {
        builder = builder.set_directory(directory);
    }
    builder
        .set_parent(window)
        .blocking_pick_folder()
        .and_then(|file| file.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
}

fn picker_initial_dir(initial_dir: Option<&str>) -> Option<PathBuf> {
    initial_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Return the snapshot already loaded during Tauri setup. Startup is instant
/// because the workspace is not scanned twice; `refresh_workspace` still
/// performs a full disk rescan.
#[tauri::command]
pub fn bootstrap(app: AppHandle, state: State<'_, AppState>) -> Result<AppSnapshot, ApiError> {
    AppSnapshot::build(&app, state.inner(), false)
}

/// Reveal the main window once the frontend has painted its startup screen.
///
/// The window starts hidden so WebView2 never exposes its blank white surface
/// while the page is loading. A Rust-side fallback timer in `lib.rs` reveals
/// the window anyway if the frontend fails to call this command.
#[tauri::command]
pub fn reveal_main_window(window: tauri::WebviewWindow) -> Result<(), ApiError> {
    window
        .show()
        .map_err(|error| ApiError::new("window_show_failed", format!("无法显示主窗口：{error}")))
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
    Ok(pick_folder(
        &app,
        &window,
        "选择项目根目录",
        picker_initial_dir(initial_dir.as_deref()),
    ))
}

/// Open the native folder picker for the destination of an export. The
/// initial folder defaults to the selected project's `exports/` directory.
#[tauri::command]
pub async fn pick_export_folder(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    project_id: Option<String>,
    initial_dir: Option<String>,
) -> Result<Option<String>, ApiError> {
    let initial = picker_initial_dir(initial_dir.as_deref())
        .or_else(|| state.project_export_directory(project_id.as_deref()).ok());
    Ok(pick_folder(
        &app,
        &window,
        "选择导出文件夹",
        initial,
    ))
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

/// Create an empty folder under the active project and return the refreshed
/// tree snapshot.
#[tauri::command]
pub fn create_project_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    parent_path: String,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.create_project_folder(&parent_path, &name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Rename an unmanaged file or folder and return the refreshed snapshot.
#[tauri::command]
pub fn rename_project_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    new_name: String,
) -> Result<AppSnapshot, ApiError> {
    state.rename_project_entry(&path, &new_name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Delete an unmanaged file or folder and return the refreshed snapshot.
#[tauri::command]
pub fn delete_project_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<AppSnapshot, ApiError> {
    state.delete_project_entry(&path)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Rename a part (display name, folder and geometry folder).
#[tauri::command]
pub fn rename_part(
    app: AppHandle,
    state: State<'_, AppState>,
    part_id: String,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.rename_part(&part_id, &name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Delete an unreferenced part and its geometry artifacts.
#[tauri::command]
pub fn delete_part(
    app: AppHandle,
    state: State<'_, AppState>,
    part_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.delete_part(&part_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Rename an assembly (display name and managed file).
#[tauri::command]
pub fn rename_assembly(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
    name: String,
) -> Result<AppSnapshot, ApiError> {
    state.rename_assembly(&assembly_id, &name)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Delete an assembly and its managed file.
#[tauri::command]
pub fn delete_assembly(
    app: AppHandle,
    state: State<'_, AppState>,
    assembly_id: String,
) -> Result<AppSnapshot, ApiError> {
    state.delete_assembly(&assembly_id)?;
    AppSnapshot::build(&app, state.inner(), true)
}

/// Open the containing folder of a project entry (or the entry itself when it
/// is a folder) in the operating system's file manager.
#[tauri::command]
pub fn reveal_project_entry(
    state: State<'_, AppState>,
    path: String,
) -> Result<(), ApiError> {
    let resolved = state.resolve_project_entry_path(&path)?;
    let directory = if resolved.is_dir() {
        resolved
    } else {
        resolved
            .parent()
            .ok_or_else(|| ApiError::new("reveal_failed", "无法确定该文件的所在文件夹。"))?
            .to_path_buf()
    };
    open_in_file_manager(&directory)
}

fn shell_visible_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn open_in_file_manager(directory: &Path) -> Result<(), ApiError> {
    let target = shell_visible_path(directory);
    #[cfg(windows)]
    let result = {
        let mut command = Command::new("explorer.exe");
        command.arg(&target);
        // explorer.exe is a GUI process, but keep every shell launch free of
        // an intermediate console window on Windows.
        command.creation_flags(CREATE_NO_WINDOW);
        command.spawn()
    };
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(&target).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open").arg(&target).spawn();
    result
        .map(|_| ())
        .map_err(|error| ApiError::new("reveal_failed", format!("无法打开文件夹：{error}")))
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

/// Export the saved `model.sculta` of a part as STEP, GLB, STL or 3MF into
/// `exports/<sanitized part name>.<ext>` and return
/// `{ format, path, relativePath, bytes }`.
#[tauri::command]
pub async fn export_part_geometry(
    state: State<'_, AppState>,
    part_id: String,
    format: String,
    destination: Option<String>,
) -> Result<GeometryExport, ApiError> {
    match destination {
        Some(destination) => {
            state
                .export_part_geometry_to(part_id, format, Some(PathBuf::from(destination)))
                .await
        }
        None => state.export_part_geometry(part_id, format).await,
    }
}

/// Export the active project as one delivery ZIP with the requested formats
/// (`step`, `glb`, `stl`, `3mf`). STEP and GLB include placed assembly files;
/// every selected format also includes one file per part. Returns the archive
/// path and its per-format file manifest.
#[tauri::command]
pub async fn export_project_bundle(
    state: State<'_, AppState>,
    formats: Vec<String>,
    destination: Option<String>,
) -> Result<ProjectExportResult, ApiError> {
    match destination {
        Some(destination) => {
            state
                .export_project_bundle_to(formats, Some(PathBuf::from(destination)))
                .await
        }
        None => state.export_project_bundle(formats).await,
    }
}

/// Read-only DSH plugin presence for the UI connection indicator. `connected`
/// is true while the latest authenticated automation heartbeat is younger than
/// the shared presence TTL; `lastSeenAgoMs` is `null` when DSH has never been
/// seen.
#[tauri::command]
pub fn get_dsh_status(state: State<'_, AppState>) -> DshStatus {
    state.dsh_status()
}
