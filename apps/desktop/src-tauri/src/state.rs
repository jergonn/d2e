use crate::error::ApiError;
use crate::sculta_bin::{resolve_sculta_binary, ScultaSearch};
use d2e_core::{
    run_part_export, run_project_export, run_sculta_generation, ConstraintKind, CoreError,
    GeometryExport, PartExportJob, PartGeometryView, PartScriptJob, PreparedPartGeometry, Project,
    ProjectExportResult, ProjectFileNode, ProjectTemplate, Workspace, WorkspaceWarning,
    EXPORTS_DIR_NAME,
};
use d2e_plugin_api::{PluginRegistry, RegisteredPlugin, RegistryError};
use d2e_plugin_demo::DemoPlugin;
use serde::Serialize;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long the latest DSH plugin heartbeat stays valid. The plugin sends a
/// heartbeat every few seconds; the UI shows DSH as connected only while the
/// last one is younger than this TTL.
pub const DSH_TTL: Duration = Duration::from_secs(6);

/// Test-only callback run by the scoped helpers while the workspace lock is
/// held, after project selection and before the scoped action. Production
/// builds never install one.
#[cfg(test)]
type ScopedOperationHook = Arc<dyn Fn() + Send + Sync>;

/// UI-facing DSH plugin presence, serialized as
/// `{ "connected": bool, "lastSeenAgoMs": number | null }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshStatus {
    /// True while a heartbeat newer than [`DSH_TTL`] exists.
    pub connected: bool,
    /// Milliseconds since the latest heartbeat, or `None` when DSH was never
    /// seen. The age is reported even after the TTL expired.
    pub last_seen_ago_ms: Option<u64>,
}

/// Process-wide application state managed by Tauri and the local automation
/// server.
///
/// The persisted workspace lives behind a shared mutex. Plugin descriptors are
/// registered once during bootstrap and are immutable afterwards. Cloning the
/// state shares the same underlying workspace and registry, so Tauri commands
/// and automation requests always observe one consistent state.
#[derive(Clone)]
pub struct AppState {
    workspace: Arc<Mutex<Workspace>>,
    plugins: Arc<PluginRegistry>,
    /// Tauri resource directory used to locate the bundled Sculta binary.
    sculta_resource_dir: Option<Arc<PathBuf>>,
    /// Latest authenticated DSH heartbeat, shared by every clone of the state.
    dsh_last_seen: Arc<Mutex<Option<Instant>>>,
    /// Serializes DSH automation operations (project preselection plus
    /// dispatch, including async geometry runs) so two automation requests
    /// cannot interleave project switches and edits. Shared by every clone,
    /// and therefore by every automation connection. Health and presence
    /// never take it; Tauri UI commands stay independent as before.
    automation_operation: Arc<Mutex<()>>,
    /// Test-only hook for deterministically observing the critical window of
    /// a scoped operation (workspace lock held, target project selected).
    #[cfg(test)]
    scoped_operation_hook: Arc<Mutex<Option<ScopedOperationHook>>>,
    /// Explicit binary for unit tests (never set in production).
    #[cfg(test)]
    sculta_binary_override: Option<PathBuf>,
}

/// Typed failures that can prevent the application from starting.
#[derive(Debug)]
pub enum StartupError {
    /// A compiled-in plugin was rejected by the registry.
    Plugins(RegistryError),
    /// The workspace file could not be opened, seeded or recovered.
    Workspace(CoreError),
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plugins(error) => write!(f, "failed to register compiled-in plugins: {error}"),
            Self::Workspace(error) => write!(f, "failed to open the workspace: {error}"),
        }
    }
}

impl std::error::Error for StartupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plugins(error) => Some(error),
            Self::Workspace(error) => Some(error),
        }
    }
}

impl From<RegistryError> for StartupError {
    fn from(error: RegistryError) -> Self {
        Self::Plugins(error)
    }
}

impl From<CoreError> for StartupError {
    fn from(error: CoreError) -> Self {
        Self::Workspace(error)
    }
}

impl AppState {
    /// Open (or seed) the per-project file store below `projects_root` and
    /// register the compiled-in plugins.
    ///
    /// This is the one wiring point for plugins: adding a first-party plugin
    /// means adding its crate as a dependency and registering it here. When
    /// an owned file was corrupt it was skipped and left untouched; the
    /// returned warning describes what was skipped or preserved and must be
    /// surfaced by the host. `session_path` is the app-level
    /// `session.json`; `legacy_workspace_path` is the old single
    /// `workspace.json`, read only to migrate an empty projects root.
    pub fn bootstrap(
        projects_root: impl AsRef<Path>,
        session_path: impl AsRef<Path>,
        legacy_workspace_path: impl AsRef<Path>,
    ) -> Result<(Self, Option<WorkspaceWarning>), StartupError> {
        let mut plugins = PluginRegistry::new();
        plugins.register(&DemoPlugin)?;
        let (mut workspace, warning) =
            Workspace::open(&projects_root, &session_path, legacy_workspace_path)?;
        // Persist undo/redo checkpoints next to the workspace/session files.
        // The projects root may be overridden by D2E_PROJECTS_ROOT, so derive
        // the history directory from the session file's parent when possible.
        let data_dir = session_path
            .as_ref()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| projects_root.as_ref().to_path_buf());
        workspace.with_history(&data_dir)?;
        Ok((
            Self {
                workspace: Arc::new(Mutex::new(workspace)),
                plugins: Arc::new(plugins),
                sculta_resource_dir: None,
                dsh_last_seen: Arc::new(Mutex::new(None)),
                automation_operation: Arc::new(Mutex::new(())),
                #[cfg(test)]
                scoped_operation_hook: Arc::new(Mutex::new(None)),
                #[cfg(test)]
                sculta_binary_override: None,
            },
            warning,
        ))
    }

    /// Attach the Tauri resource directory used to locate the bundled Sculta
    /// executable. Without it the environment, executable directory and
    /// development fallback are still searched.
    pub fn with_sculta_resource_dir(mut self, resource_dir: impl Into<PathBuf>) -> Self {
        self.sculta_resource_dir = Some(Arc::new(resource_dir.into()));
        self
    }

    #[cfg(test)]
    pub(crate) fn set_sculta_binary_for_tests(&mut self, binary: &Path) {
        self.sculta_binary_override = Some(binary.to_path_buf());
    }

    /// Record an authenticated DSH heartbeat. Shared by all clones of this
    /// state; the presence lock is independent from the workspace lock.
    pub fn mark_dsh_seen(&self) {
        *self
            .dsh_last_seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    }

    /// Current DSH plugin presence for the read-only UI indicator.
    pub fn dsh_status(&self) -> DshStatus {
        self.dsh_status_at(Instant::now())
    }

    fn dsh_status_at(&self, now: Instant) -> DshStatus {
        let last_seen = *self
            .dsh_last_seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match last_seen {
            Some(seen) => {
                let age = now.saturating_duration_since(seen);
                DshStatus {
                    connected: age < DSH_TTL,
                    last_seen_ago_ms: Some(u64::try_from(age.as_millis()).unwrap_or(u64::MAX)),
                }
            }
            None => DshStatus {
                connected: false,
                last_seen_ago_ms: None,
            },
        }
    }

    #[cfg(test)]
    fn set_dsh_last_seen_for_tests(&self, at: Option<Instant>) {
        *self
            .dsh_last_seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = at;
    }

    fn lock_workspace(&self) -> Result<MutexGuard<'_, Workspace>, ApiError> {
        // A poisoned lock means an earlier thread panicked mid-operation.
        // Report a typed error instead of propagating the panic to the caller.
        self.workspace
            .lock()
            .map_err(|_| ApiError::state_unavailable())
    }

    /// Absolute projects root, for read-only requests such as the automation
    /// health probe. The workspace lock is only taken for this short read.
    pub fn projects_root(&self) -> Result<String, ApiError> {
        Ok(self.lock_workspace()?.root().to_string_lossy().into_owned())
    }

    /// Id of the active project, for callers that need to detect a project
    /// switch without building a full snapshot.
    pub fn active_project_id(&self) -> Result<String, ApiError> {
        Ok(self.lock_workspace()?.active_project_id().to_owned())
    }

    /// Acquire the DSH automation operation lock. Holding the guard makes
    /// project preselection and dispatch one indivisible step with respect to
    /// other automation requests. A poisoned lock is recovered: workspace
    /// mutations commit through a candidate state, so a panicking request
    /// cannot leave half-applied domain state behind and automation stays
    /// usable.
    pub(crate) fn lock_automation_operation(&self) -> MutexGuard<'_, ()> {
        self.automation_operation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Rescan the projects root from disk (picking up externally added,
    /// changed or deleted files) and rebuild the active project's file tree.
    pub fn reload_workspace(&self) -> Result<(), ApiError> {
        self.lock_workspace()?.reload()?;
        Ok(())
    }

    /// Restore the previous persisted workspace state from the undo stack.
    pub fn undo(&self) -> Result<(), ApiError> {
        self.lock_workspace()?.undo()?;
        Ok(())
    }

    /// Re-apply the persisted workspace state undone by the last [`Self::undo`].
    pub fn redo(&self) -> Result<(), ApiError> {
        self.lock_workspace()?.redo()?;
        Ok(())
    }

    /// Return the snapshot loaded at startup without rescanning the disk.
    pub fn snapshot_data_cached(&self) -> Result<SnapshotData, ApiError> {
        let workspace = self.lock_workspace()?;
        Self::snapshot_data_from(&workspace, &self.plugins)
    }

    /// Create a project, make it active and persist it before returning.
    pub fn create_project(&self, name: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.create_project(name)?;
        Ok(())
    }

    /// Create a project from a built-in template, make it active and persist
    /// it before returning.
    pub fn create_project_from_template(
        &self,
        name: &str,
        template: ProjectTemplate,
    ) -> Result<(), ApiError> {
        self.lock_workspace()?
            .create_project_from_template(name, template)?;
        Ok(())
    }

    /// Create a project from a built-in template at a user-selected projects
    /// root. A different root becomes the active workspace location; the old
    /// root's files are left untouched. Returns the new root when it changed
    /// so the host can persist the choice.
    pub fn create_project_from_template_in(
        &self,
        name: &str,
        template: ProjectTemplate,
        projects_root: &Path,
    ) -> Result<Option<PathBuf>, ApiError> {
        let target = validate_projects_root(projects_root)?;
        let _operation = self.lock_automation_operation();
        let mut workspace = self.lock_workspace()?;
        if same_directory(workspace.root(), &target) {
            workspace.create_project_from_template(name, template)?;
            return Ok(None);
        }
        let data_dir = workspace
            .session_path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace.root().to_path_buf());
        let (mut candidate, warning) = Workspace::open_for_creation(
            &target,
            workspace.session_path(),
            workspace.legacy_workspace_path(),
        )?;
        candidate.with_history(&data_dir)?;
        candidate.create_project_from_template(name, template)?;
        if let Some(warning) = warning {
            eprintln!("3D2Everything: {}", warning.message);
        }
        *workspace = candidate;
        Ok(Some(target))
    }

    /// Switch the active projects root to another existing folder without
    /// creating a project. The target must already contain at least one valid
    /// project; creating a project in a new or empty folder goes through
    /// [`Self::create_project_from_template_in`] instead. Files at the old root
    /// stay untouched.
    pub fn set_projects_root(&self, projects_root: &Path) -> Result<(), ApiError> {
        let target = validate_projects_root(projects_root)?;
        let _operation = self.lock_automation_operation();
        let mut workspace = self.lock_workspace()?;
        if same_directory(workspace.root(), &target) {
            return Ok(());
        }
        let data_dir = workspace
            .session_path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace.root().to_path_buf());
        let (mut candidate, warning) = Workspace::open_for_creation(
            &target,
            workspace.session_path(),
            workspace.legacy_workspace_path(),
        )?;
        if candidate.projects().is_empty() {
            return Err(ApiError::new(
                "projects_root_empty",
                format!(
                    "所选位置中没有可用项目：{}。请使用“新建项目”选择该位置创建项目。",
                    target.display()
                ),
            ));
        }
        candidate.with_history(&data_dir)?;
        if let Some(warning) = warning {
            eprintln!("3D2Everything: {}", warning.message);
        }
        *workspace = candidate;
        Ok(())
    }

    /// Make `project_id` the active project only when it is not active
    /// already. Repeated tool calls targeting the same project therefore do
    /// not rewrite `session.json`; unknown ids surface the core
    /// `project_not_found` error and leave the selection untouched.
    ///
    /// The automation dispatcher no longer calls this before a separate
    /// mutation (that sequence was not atomic against UI commands); it uses
    /// the single-lock scoped helpers below instead. This method remains the
    /// standalone selection API, so it is intentionally kept even though only
    /// tests exercise it directly.
    #[allow(dead_code)]
    pub fn ensure_project(&self, project_id: &str) -> Result<(), ApiError> {
        let mut workspace = self.lock_workspace()?;
        select_project_for_automation(&mut workspace, Some(project_id))
    }

    /// Lock the workspace once, make `project_id` active when provided (and
    /// not already active), and run `action` while that guard is still held.
    ///
    /// This is what makes DSH project-scoped automation atomic against Tauri
    /// UI commands: the UI takes the same workspace lock, so it cannot switch
    /// or create a project between target selection and the action. No
    /// separate `ensure_project` call is made before this helper.
    pub(crate) fn with_project<T>(
        &self,
        project_id: Option<&str>,
        action: impl FnOnce(&mut Workspace) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut workspace = self.lock_workspace()?;
        select_project_for_automation(&mut workspace, project_id)?;
        #[cfg(test)]
        self.run_scoped_operation_hook();
        action(&mut workspace)
    }

    /// Like [`Self::with_project`], but also builds the IPC snapshot from the
    /// same held workspace after `action` succeeds. The response therefore
    /// describes the action's target project, and the write and its read-back
    /// cannot be separated by a UI project switch or project creation.
    pub(crate) fn with_project_snapshot(
        &self,
        project_id: Option<&str>,
        action: impl FnOnce(&mut Workspace) -> Result<(), ApiError>,
    ) -> Result<SnapshotData, ApiError> {
        let mut workspace = self.lock_workspace()?;
        select_project_for_automation(&mut workspace, project_id)?;
        #[cfg(test)]
        self.run_scoped_operation_hook();
        action(&mut workspace)?;
        Self::snapshot_data_from(&workspace, &self.plugins)
    }

    #[cfg(test)]
    pub(crate) fn set_scoped_operation_hook_for_tests(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .scoped_operation_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    #[cfg(test)]
    fn run_scoped_operation_hook(&self) {
        let hook = self
            .scoped_operation_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Switch the active project and persist the selection.
    pub fn switch_project(&self, project_id: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.switch_project(project_id)?;
        Ok(())
    }

    /// Add a placeholder part to the active project and persist it.
    pub fn create_part(&self, name: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.create_part(name)?;
        Ok(())
    }

    /// Add an empty placeholder assembly to the active project and persist it.
    pub fn create_assembly(&self, name: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.create_assembly(name)?;
        Ok(())
    }

    /// Create an empty folder below the active project and return its
    /// project-relative path.
    pub fn create_project_folder(
        &self,
        parent_rel_path: &str,
        name: &str,
    ) -> Result<String, ApiError> {
        Ok(self
            .lock_workspace()?
            .create_project_folder(parent_rel_path, name)?)
    }

    /// Rename an unmanaged project entry and return its new relative path.
    pub fn rename_project_entry(
        &self,
        rel_path: &str,
        new_name: &str,
    ) -> Result<String, ApiError> {
        Ok(self
            .lock_workspace()?
            .rename_project_entry(rel_path, new_name)?)
    }

    /// Delete an unmanaged project file or folder.
    pub fn delete_project_entry(&self, rel_path: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.delete_project_entry(rel_path)?;
        Ok(())
    }

    /// Rename a part (display name and managed folders).
    pub fn rename_part(&self, part_id: &str, name: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.rename_part(part_id, name)?;
        Ok(())
    }

    /// Delete an unreferenced part and its geometry artifacts.
    pub fn delete_part(&self, part_id: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.delete_part(part_id)?;
        Ok(())
    }

    /// Rename an assembly and its managed file.
    pub fn rename_assembly(&self, assembly_id: &str, name: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.rename_assembly(assembly_id, name)?;
        Ok(())
    }

    /// Delete an assembly and its file.
    pub fn delete_assembly(&self, assembly_id: &str) -> Result<(), ApiError> {
        self.lock_workspace()?.delete_assembly(assembly_id)?;
        Ok(())
    }

    /// Canonical absolute path of a project entry for host-owned reveal
    /// actions. An empty relative path refers to the project folder.
    pub fn resolve_project_entry_path(&self, rel_path: &str) -> Result<PathBuf, ApiError> {
        Ok(self
            .lock_workspace()?
            .resolve_project_entry_path(rel_path)?)
    }

    /// Add a part instance to an assembly of the active project and persist
    /// the solved assembly.
    pub fn add_assembly_instance(&self, assembly_id: &str, part_id: &str) -> Result<(), ApiError> {
        self.lock_workspace()?
            .add_assembly_instance(assembly_id, part_id)?;
        Ok(())
    }

    /// Remove an instance (and its constraints) from an assembly and persist.
    pub fn remove_assembly_instance(
        &self,
        assembly_id: &str,
        instance_id: &str,
    ) -> Result<(), ApiError> {
        self.lock_workspace()?
            .remove_assembly_instance(assembly_id, instance_id)?;
        Ok(())
    }

    /// Replace an instance's translation and quaternion, re-solve and persist.
    pub fn set_instance_transform(
        &self,
        assembly_id: &str,
        instance_id: &str,
        translation: [f64; 3],
        rotation: [f64; 4],
    ) -> Result<(), ApiError> {
        self.lock_workspace()?.set_instance_transform(
            assembly_id,
            instance_id,
            translation,
            rotation,
        )?;
        Ok(())
    }

    /// Toggle whether an instance is fixed, re-solve and persist.
    pub fn set_instance_fixed(
        &self,
        assembly_id: &str,
        instance_id: &str,
        fixed: bool,
    ) -> Result<(), ApiError> {
        self.lock_workspace()?
            .set_instance_fixed(assembly_id, instance_id, fixed)?;
        Ok(())
    }

    /// Add an anchor-based constraint, solve and persist. Conflicts and
    /// validation errors are returned as `ApiError` with the core error code
    /// and leave the state and the workspace file untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn add_assembly_constraint(
        &self,
        assembly_id: &str,
        kind: ConstraintKind,
        a_instance_id: &str,
        a_anchor_id: &str,
        b_instance_id: &str,
        b_anchor_id: &str,
        offset: f64,
    ) -> Result<(), ApiError> {
        self.lock_workspace()?.add_assembly_constraint(
            assembly_id,
            kind,
            a_instance_id,
            a_anchor_id,
            b_instance_id,
            b_anchor_id,
            offset,
        )?;
        Ok(())
    }

    /// Remove a constraint and persist; transforms are left where they are.
    pub fn remove_assembly_constraint(
        &self,
        assembly_id: &str,
        constraint_id: &str,
    ) -> Result<(), ApiError> {
        self.lock_workspace()?
            .remove_assembly_constraint(assembly_id, constraint_id)?;
        Ok(())
    }

    /// Read a part's saved Sculta script from the active project; `""` when
    /// the part has no `model.sculta` yet.
    pub fn load_part_script(&self, part_id: &str) -> Result<String, ApiError> {
        Ok(self.lock_workspace()?.load_part_script(part_id)?)
    }

    /// Validate + atomically save the script, run the bundled Sculta engine on
    /// the blocking pool without holding the workspace lock, then commit the
    /// artifacts under a short lock. A failed or invalid run keeps the previous
    /// geometry/metadata while the edited script stays saved.
    pub async fn generate_part_geometry(
        &self,
        part_id: String,
        script: String,
    ) -> Result<(), ApiError> {
        let (_, result) = self.generate_part_geometry_inner(part_id, script).await;
        result.map(|_| ())
    }

    /// Shared generation implementation. Returns `(script_saved, result)`:
    /// once the script has been saved to disk, callers must treat the
    /// workspace as changed even when the Sculta run or commit fails.
    async fn generate_part_geometry_inner(
        &self,
        part_id: String,
        script: String,
    ) -> (bool, Result<PartGeometryView, ApiError>) {
        let job = {
            let mut workspace = match self.lock_workspace() {
                Ok(workspace) => workspace,
                Err(error) => return (false, Err(error)),
            };
            match workspace.save_part_script(&part_id, &script) {
                Ok(job) => job,
                Err(error) => return (false, Err(ApiError::from(error))),
            }
        };
        let prepared = match self.run_sculta_generation_job(&job).await {
            Ok(prepared) => prepared,
            Err(error) => return (true, Err(error)),
        };
        let mut workspace = match self.lock_workspace() {
            Ok(workspace) => workspace,
            Err(error) => return (true, Err(error)),
        };
        // `commit_part_geometry` re-validates the active project, part and
        // saved script and leaves the previous geometry untouched on failure.
        match workspace.commit_part_geometry(&job, prepared) {
            Ok(view) => (true, Ok(view)),
            Err(error) => (true, Err(ApiError::from(error))),
        }
    }

    /// Automation-scoped geometry generation. Under one workspace lock it
    /// selects `project_id`, lets `parse` read the route fields, and validates
    /// and atomically saves the script. Sculta then runs without the workspace
    /// lock; the final lock commits the prepared geometry and builds the IPC
    /// snapshot from the same guard.
    ///
    /// `commit_part_geometry` re-validates that the active project is still the
    /// job's pinned target, so a Tauri `switch_project`/`create_project` during
    /// the Sculta run makes the commit fail instead of redirecting the write.
    pub(crate) async fn generate_part_geometry_scoped<F>(
        &self,
        project_id: Option<&str>,
        parse: F,
    ) -> Result<SnapshotData, ApiError>
    where
        F: FnOnce() -> Result<(String, String), ApiError>,
    {
        let job = {
            let mut workspace = self.lock_workspace()?;
            select_project_for_automation(&mut workspace, project_id)?;
            let (part_id, script) = parse()?;
            workspace.save_part_script(&part_id, &script)?
        };
        let prepared = self.run_sculta_generation_job(&job).await?;
        let mut workspace = self.lock_workspace()?;
        workspace.commit_part_geometry(&job, prepared)?;
        Self::snapshot_data_from(&workspace, &self.plugins)
    }

    /// Resolve the pinned Sculta engine and evaluate `job` on the blocking
    /// pool. The workspace lock is not held while Sculta runs.
    async fn run_sculta_generation_job(
        &self,
        job: &PartScriptJob,
    ) -> Result<PreparedPartGeometry, ApiError> {
        let binary = self.resolve_sculta_binary()?;
        let run_job = job.clone();
        tauri::async_runtime::spawn_blocking(move || run_sculta_generation(&run_job, &binary))
            .await
            .map_err(|_| {
                ApiError::new(
                    "sculta_evaluation_failed",
                    "Sculta 评估任务未能完成，请重试。",
                )
            })
            .and_then(|result| result.map_err(ApiError::from))
    }

    /// Read raw GLB bytes of the part's current geometry view. File-only: it
    /// never launches Sculta and rejects missing/invalid metadata or files.
    pub fn read_part_glb(&self, part_id: &str) -> Result<Vec<u8>, ApiError> {
        Ok(self.lock_workspace()?.read_part_glb(part_id)?)
    }

    /// Validate the export plan, then run Sculta on the blocking pool against
    /// the saved script without holding the workspace lock. Writes
    /// `exports/<sanitized part name>.<ext>` and verifies a non-empty file.
    pub async fn export_part_geometry(
        &self,
        part_id: String,
        format: String,
    ) -> Result<GeometryExport, ApiError> {
        self.export_part_geometry_to(part_id, format, None).await
    }

    /// Export the saved part script to the default `exports/` folder or to a
    /// user-selected absolute destination directory.
    pub async fn export_part_geometry_to(
        &self,
        part_id: String,
        format: String,
        destination: Option<PathBuf>,
    ) -> Result<GeometryExport, ApiError> {
        let destination = destination
            .as_deref()
            .map(validate_export_destination)
            .transpose()?;
        let (before, job) = {
            let workspace = self.lock_workspace()?;
            let before = workspace.capture_delta_for_host()?;
            let job = workspace.plan_part_export_to(&part_id, &format, destination.as_deref())?;
            (before, job)
        };
        let export = self.run_part_export_job(job).await?;
        self.lock_workspace()?.record_delta_for_host(before)?;
        Ok(export)
    }

    /// Plan a delivery ZIP for the active project, then run Sculta and package
    /// the archive on the blocking pool without holding the workspace lock.
    pub async fn export_project_bundle(
        &self,
        formats: Vec<String>,
    ) -> Result<ProjectExportResult, ApiError> {
        self.export_project_bundle_to(formats, None).await
    }

    /// Export the active project delivery ZIP to the default `exports/` folder
    /// or to a user-selected absolute destination directory.
    pub async fn export_project_bundle_to(
        &self,
        formats: Vec<String>,
        destination: Option<PathBuf>,
    ) -> Result<ProjectExportResult, ApiError> {
        let destination = destination
            .as_deref()
            .map(validate_export_destination)
            .transpose()?;
        let (before, job) = {
            let workspace = self.lock_workspace()?;
            let before = workspace.capture_delta_for_host()?;
            let job = workspace.plan_project_export_to(&formats, destination.as_deref())?;
            (before, job)
        };
        let binary = self.resolve_sculta_binary()?;
        let export_job = job.clone();
        let export =
            tauri::async_runtime::spawn_blocking(move || run_project_export(&export_job, &binary))
                .await
                .map_err(|_| ApiError::new("export_failed", "项目导出任务未能完成，请重试。"))?
                .map_err(ApiError::from)?;
        self.lock_workspace()?.record_delta_for_host(before)?;
        Ok(export)
    }

    /// Directory used as the starting point for the export folder picker:
    /// a project's `exports/` folder when it exists, otherwise its project
    /// folder.
    pub fn project_export_directory(&self, project_id: Option<&str>) -> Result<PathBuf, ApiError> {
        let workspace = self.lock_workspace()?;
        let id = project_id.unwrap_or_else(|| workspace.active_project_id());
        if !workspace.projects().iter().any(|project| project.id == id) {
            return Err(CoreError::ProjectNotFound(id.to_owned()).into());
        }
        let project_dir = workspace.root().join(id);
        let exports = project_dir.join(EXPORTS_DIR_NAME);
        Ok(if exports.is_dir() { exports } else { project_dir })
    }

    /// Automation-scoped delivery export. The planned job pins absolute paths
    /// for the selected project, so Sculta and ZIP work runs without the
    /// workspace lock and cannot be redirected by a later UI project switch.
    pub(crate) async fn export_project_bundle_scoped<F>(
        &self,
        project_id: Option<&str>,
        parse: F,
    ) -> Result<ProjectExportResult, ApiError>
    where
        F: FnOnce() -> Result<Vec<String>, ApiError>,
    {
        let (before, job) = {
            let mut workspace = self.lock_workspace()?;
            select_project_for_automation(&mut workspace, project_id)?;
            let formats = parse()?;
            let before = workspace.capture_delta_for_host()?;
            let job = workspace.plan_project_export(&formats)?;
            (before, job)
        };
        let binary = self.resolve_sculta_binary()?;
        let export =
            tauri::async_runtime::spawn_blocking(move || run_project_export(&job, &binary))
                .await
                .map_err(|_| ApiError::new("export_failed", "项目导出任务未能完成，请重试。"))?
                .map_err(ApiError::from)?;
        self.lock_workspace()?.record_delta_for_host(before)?;
        Ok(export)
    }

    /// Automation-scoped export. Under one workspace lock it selects
    /// `project_id`, lets `parse` read the route fields, and plans the export
    /// against that project. The planned job carries the target project's
    /// absolute script and output paths, so Sculta runs without the workspace
    /// lock and a Tauri project switch cannot redirect the write to another
    /// project.
    pub(crate) async fn export_part_geometry_scoped<F>(
        &self,
        project_id: Option<&str>,
        parse: F,
    ) -> Result<GeometryExport, ApiError>
    where
        F: FnOnce() -> Result<(String, String), ApiError>,
    {
        let (before, job) = {
            let mut workspace = self.lock_workspace()?;
            select_project_for_automation(&mut workspace, project_id)?;
            let (part_id, format) = parse()?;
            let before = workspace.capture_delta_for_host()?;
            let job = workspace.plan_part_export(&part_id, &format)?;
            (before, job)
        };
        let export = self.run_part_export_job(job).await?;
        self.lock_workspace()?.record_delta_for_host(before)?;
        Ok(export)
    }

    /// Run a planned export on the blocking pool without holding the
    /// workspace lock.
    async fn run_part_export_job(&self, job: PartExportJob) -> Result<GeometryExport, ApiError> {
        let binary = self.resolve_sculta_binary()?;
        tauri::async_runtime::spawn_blocking(move || run_part_export(&job, &binary))
            .await
            .map_err(|_| ApiError::new("export_failed", "几何导出任务未能完成，请重试。"))?
            .map_err(ApiError::from)
    }

    /// Resolve the pinned Sculta executable in the contract order. Unit tests
    /// can inject an explicit binary path without touching process-wide env.
    fn resolve_sculta_binary(&self) -> Result<PathBuf, ApiError> {
        #[cfg(test)]
        if let Some(binary) = &self.sculta_binary_override {
            if binary.is_file() {
                return Ok(binary.clone());
            }
            return Err(CoreError::ScultaNotAvailable {
                checked: vec![binary.display().to_string()],
            }
            .into());
        }
        resolve_sculta_binary(&ScultaSearch::from_process(
            self.sculta_resource_dir.as_deref().cloned(),
        ))
        .map_err(ApiError::from)
    }

    /// Clone a consistent snapshot of projects, the active project id, the
    /// projects root, the active project's real disk tree and plugin
    /// descriptors for IPC.
    pub fn snapshot_data(&self) -> Result<SnapshotData, ApiError> {
        let workspace = self.lock_workspace()?;
        Self::snapshot_data_from(&workspace, &self.plugins)
    }

    fn snapshot_data_from(
        workspace: &Workspace,
        plugins: &PluginRegistry,
    ) -> Result<SnapshotData, ApiError> {
        Ok(SnapshotData {
            projects: workspace.projects().to_vec(),
            active_project_id: workspace.active_project_id().to_owned(),
            projects_root: workspace.root().to_string_lossy().into_owned(),
            files: workspace.files(),
            geometries: workspace.part_geometries(),
            plugins: plugins.plugins().to_vec(),
        })
    }
}

/// Make `project_id` active inside an already-held workspace guard. When the
/// project is already active (the common repeated-tool-call case) the session
/// file is not rewritten; otherwise the core `switch_project` validation runs.
fn select_project_for_automation(
    workspace: &mut Workspace,
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    let Some(project_id) = project_id else {
        return Ok(());
    };
    if workspace.active_project_id() != project_id {
        workspace.switch_project(project_id)?;
    }
    Ok(())
}

/// Validate a projects root typed or picked in the UI. Relative paths are
/// rejected because their meaning depends on the process working directory.
fn validate_projects_root(path: &Path) -> Result<PathBuf, ApiError> {
    let raw = path.to_string_lossy();
    let mut trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    if trimmed.is_empty() {
        return Err(ApiError::new(
            "invalid_projects_root",
            "请选择项目位置。项目需要保存在一个绝对路径中。",
        ));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err(ApiError::new(
            "invalid_projects_root",
            format!("项目位置必须是绝对路径：{trimmed}"),
        ));
    }
    if candidate.exists() && !candidate.is_dir() {
        return Err(ApiError::new(
            "invalid_projects_root",
            format!("项目位置不是文件夹：{trimmed}"),
        ));
    }
    Ok(candidate)
}

/// Validate an optional user-selected export destination. `None` means the
/// project's default `exports/` folder. A custom destination must be an
/// absolute path and, if it already exists, a directory.
fn validate_export_destination(path: &Path) -> Result<PathBuf, ApiError> {
    let raw = path.to_string_lossy();
    let mut trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    if trimmed.is_empty() {
        return Err(ApiError::new(
            "invalid_export_destination",
            "请选择导出文件夹，或恢复为项目默认的 exports 目录。",
        ));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err(ApiError::new(
            "invalid_export_destination",
            format!("导出位置必须是绝对路径：{trimmed}"),
        ));
    }
    if candidate.exists() && !candidate.is_dir() {
        return Err(ApiError::new(
            "invalid_export_destination",
            format!("导出位置不是文件夹：{trimmed}"),
        ));
    }
    Ok(candidate)
}

/// Compare directories after resolving symlinks, junctions and Windows path
/// casing. Non-existent paths fall back to a lexical comparison.
fn same_directory(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// The core and plugin parts of a UI snapshot (everything except process info).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotData {
    pub projects: Vec<Project>,
    pub active_project_id: String,
    pub projects_root: String,
    pub files: Vec<ProjectFileNode>,
    /// Successful, single-solid, watertight part geometries of the active
    /// project, rebuilt from `geometry/<folder>/geometry.json` on every call.
    pub geometries: Vec<PartGeometryView>,
    pub plugins: Vec<RegisteredPlugin>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2e_core::WORKSPACE_FILE_NAME;
    use d2e_plugin_api::ContributionKind;
    use std::error::Error as _;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let serial = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "d2e-desktop-{label}-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temporary test directory");
            Self { path }
        }

        /// The projects root. It does not exist yet, so every test also
        /// exercises directory creation by the store.
        fn workspace_path(&self) -> PathBuf {
            self.path.join("projects-root")
        }

        /// App-level data directory (`session.json` and the legacy
        /// `workspace.json`), a sibling of the projects root.
        fn app_data(&self) -> PathBuf {
            self.path.join("app-data")
        }

        fn session_path(&self) -> PathBuf {
            self.app_data().join(d2e_core::SESSION_FILE_NAME)
        }

        fn legacy_path(&self) -> PathBuf {
            self.app_data().join(WORKSPACE_FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn bootstrap_at(path: &Path) -> Result<(AppState, Option<WorkspaceWarning>), StartupError> {
        let data_dir = path
            .parent()
            .expect("projects root has a parent")
            .join("app-data");
        AppState::bootstrap(
            path,
            data_dir.join(d2e_core::SESSION_FILE_NAME),
            data_dir.join(WORKSPACE_FILE_NAME),
        )
    }

    fn bootstrap_temp(dir: &TempDir) -> AppState {
        let (state, warning) = bootstrap_at(&dir.workspace_path()).expect("bootstrap succeeds");
        assert!(warning.is_none(), "a fresh workspace must not warn");
        state
    }

    /// Sorted (relative path, exact bytes) of every file below `root`.
    fn disk_image(root: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .expect("inside root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push((rel, fs::read(&path).expect("read file")));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn find_node<'a>(
        nodes: &'a [d2e_core::ProjectFileNode],
        path: &str,
    ) -> Option<&'a d2e_core::ProjectFileNode> {
        for node in nodes {
            if node.path == path {
                return Some(node);
            }
            if let Some(found) = find_node(&node.children, path) {
                return Some(found);
            }
        }
        None
    }

    fn copy_dir_all(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create copy dir");
        for entry in fs::read_dir(from).expect("read source dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_dir_all(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }

    #[test]
    fn bootstrap_exposes_the_seeded_workspace_and_the_built_in_plugin() {
        let dir = TempDir::new("seed");
        let path = dir.workspace_path();
        let (state, warning) =
            bootstrap_at(&path).expect("built-in plugin registration and workspace open succeed");
        assert!(warning.is_none());
        assert!(
            path.join("遥控车底盘/project.json").is_file(),
            "seeding must be written as real project files on first start"
        );
        assert!(path.join("遥控车底盘/parts/底盘/part.json").is_file());
        assert!(path.join("遥控车底盘/parts/电池托盘/part.json").is_file());
        assert!(path
            .join("遥控车底盘/assemblies/底盘总成.assembly.json")
            .is_file());
        for folder in ["geometry", "drawings", "exports", "history"] {
            assert!(path.join("遥控车底盘").join(folder).is_dir());
        }
        assert!(dir.session_path().is_file());
        assert!(dir.session_path().starts_with(dir.app_data()));
        let snapshot = state.snapshot_data().expect("state lock must be available");

        assert_eq!(snapshot.projects.len(), 1);
        assert_eq!(snapshot.projects[0].name, "遥控车底盘");
        assert_eq!(
            snapshot.projects[0].id, "遥控车底盘",
            "project id is the folder name"
        );
        assert_eq!(snapshot.projects[0].parts.len(), 5);
        assert_eq!(snapshot.projects[0].assemblies.len(), 1);
        assert_eq!(snapshot.projects[0].assemblies[0].name, "底盘总成");
        assert_eq!(snapshot.active_project_id, snapshot.projects[0].id);
        assert_eq!(snapshot.projects_root, path.to_string_lossy());
        assert_eq!(
            snapshot
                .files
                .iter()
                .map(|node| node.path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "assemblies",
                "drawings",
                "exports",
                "geometry",
                "history",
                "parts",
                "project.json"
            ],
            "thumbnail tree is scanned from the real active project folder"
        );
        let part_node = find_node(&snapshot.files, "parts/底盘/part.json").expect("part node");
        assert_eq!(part_node.kind, d2e_core::ProjectFileKind::Part);
        assert_eq!(part_node.entity_id.as_deref(), Some("part-0001"));
        assert!(part_node.children.is_empty());
        let assembly_node =
            find_node(&snapshot.files, "assemblies/底盘总成.assembly.json").expect("assembly node");
        assert_eq!(assembly_node.kind, d2e_core::ProjectFileKind::Assembly);
        assert_eq!(assembly_node.entity_id.as_deref(), Some("assembly-0006"));
        let history = find_node(&snapshot.files, "history").expect("history folder");
        assert_eq!(history.kind, d2e_core::ProjectFileKind::Folder);
        assert!(history.children.is_empty());
        assert!(history.entity_id.is_none());
        let project_json = find_node(&snapshot.files, "project.json").expect("project.json");
        assert_eq!(project_json.kind, d2e_core::ProjectFileKind::File);
        assert!(project_json.entity_id.is_none());
        assert!(project_json.children.is_empty());

        assert_eq!(snapshot.plugins.len(), 1);
        assert_eq!(snapshot.plugins[0].manifest.id, "d2e.demo");
        assert_eq!(snapshot.plugins[0].contributions.len(), 1);
        assert!(snapshot.plugins[0]
            .contributions
            .iter()
            .any(|contribution| contribution.kind == ContributionKind::Template));
    }

    #[test]
    fn create_project_in_a_new_root_switches_workspace_without_moving_old_files() {
        let dir = TempDir::new("chosen-root");
        let state = bootstrap_temp(&dir);
        let old_root = dir.workspace_path();
        let old_project = old_root.join("遥控车底盘/project.json");
        assert!(old_project.is_file());

        let new_root = dir.path.join("my projects").join("D2E");
        assert!(!new_root.exists());
        let changed = state
            .create_project_from_template_in("任意位置项目", ProjectTemplate::Empty, &new_root)
            .expect("create in a chosen root");
        assert_eq!(changed.as_deref(), Some(new_root.as_path()));
        let snapshot = state.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects_root, new_root.to_string_lossy());
        assert_eq!(snapshot.active_project_id, "任意位置项目");
        assert!(new_root.join("任意位置项目/project.json").is_file());
        assert!(
            !new_root.join("遥控车底盘").exists(),
            "the chosen root must not receive an unwanted seed project"
        );
        assert!(
            old_project.is_file(),
            "switching location must leave the previous root untouched"
        );

        let changed_again = state
            .create_project_from_template_in("第二个项目", ProjectTemplate::Empty, &new_root)
            .expect("create in the current root");
        assert!(
            changed_again.is_none(),
            "the current root is not reported as changed"
        );
        assert!(new_root.join("第二个项目/project.json").is_file());
        assert!(new_root.join("任意位置项目/project.json").is_file());

        let relative = state
            .create_project_from_template_in(
                "相对路径",
                ProjectTemplate::Empty,
                Path::new("relative-root"),
            )
            .expect_err("relative roots must be rejected");
        assert_eq!(relative.code, "invalid_projects_root");
        let file = dir.path.join("not-a-directory.txt");
        fs::write(&file, b"x").expect("write file");
        let not_a_dir = state
            .create_project_from_template_in("指向文件", ProjectTemplate::Empty, &file)
            .expect_err("file roots must be rejected");
        assert_eq!(not_a_dir.code, "invalid_projects_root");
        assert_eq!(
            state.snapshot_data().expect("snapshot").projects_root,
            new_root.to_string_lossy(),
            "failed attempts must leave the active root unchanged"
        );
    }

    #[test]
    fn set_projects_root_switches_between_existing_locations_and_rejects_empty_roots() {
        let dir = TempDir::new("switch-root");
        let state = bootstrap_temp(&dir);
        let old_root = dir.workspace_path();
        let other_root = dir.path.join("other-root");
        state
            .create_project_from_template_in("另一个位置", ProjectTemplate::Empty, &other_root)
            .expect("create project in the other root");
        assert_eq!(
            state.snapshot_data().expect("snapshot").projects_root,
            other_root.to_string_lossy()
        );

        state
            .set_projects_root(&old_root)
            .expect("switch back to the original root");
        let snapshot = state.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects_root, old_root.to_string_lossy());
        assert!(snapshot
            .projects
            .iter()
            .any(|project| project.name == "遥控车底盘"));
        assert!(old_root.join("遥控车底盘/project.json").is_file());

        let empty_root = dir.path.join("empty-root");
        fs::create_dir_all(&empty_root).expect("create empty root");
        let error = state
            .set_projects_root(&empty_root)
            .expect_err("an empty root cannot be opened for browsing");
        assert_eq!(error.code, "projects_root_empty");
        assert_eq!(
            state.snapshot_data().expect("snapshot").projects_root,
            old_root.to_string_lossy(),
            "a rejected root change must leave the active root unchanged"
        );

        state
            .set_projects_root(&old_root)
            .expect("selecting the active root is a no-op");
        let relative = state
            .set_projects_root(Path::new("relative-root"))
            .expect_err("relative roots must be rejected");
        assert_eq!(relative.code, "invalid_projects_root");
    }

    #[test]
    fn create_switch_and_new_items_persist_across_bootstrap() {
        let dir = TempDir::new("roundtrip");
        let root = dir.workspace_path();

        let seed_id = {
            let state = bootstrap_temp(&dir);
            let seed_id = state.snapshot_data().expect("snapshot").active_project_id;

            state.create_project("  新项目  ").expect("valid name");
            state.create_part("  悬挂摆臂  ").expect("valid part name");
            state
                .create_assembly("  悬挂总成  ")
                .expect("valid assembly name");
            let snapshot = state.snapshot_data().expect("snapshot");
            assert_eq!(snapshot.projects.len(), 2);
            let created = snapshot
                .projects
                .iter()
                .find(|project| project.id == snapshot.active_project_id)
                .expect("the new project is active");
            assert_eq!(created.id, "新项目");
            assert_eq!(created.name, "新项目");
            assert_eq!(snapshot.active_project_id, created.id);
            assert_eq!(created.parts.len(), 1);
            assert_eq!(created.parts[0].name, "悬挂摆臂");
            assert_eq!(created.assemblies.len(), 1);
            assert_eq!(created.assemblies[0].name, "悬挂总成");
            assert!(created.assemblies[0].instances.is_empty());
            assert!(created.assemblies[0].constraints.is_empty());
            assert_eq!(snapshot.plugins.len(), 1, "plugins survive core mutations");
            assert!(root.join("新项目/parts/悬挂摆臂/part.json").is_file());
            assert!(root
                .join("新项目/assemblies/悬挂总成.assembly.json")
                .is_file());
            assert_eq!(
                created.parts[0].id, "part-0001",
                "ids are scoped per project"
            );
            assert_eq!(created.assemblies[0].id, "assembly-0002");
            let tree = state.snapshot_data().expect("snapshot").files;
            assert!(find_node(&tree, "parts/悬挂摆臂/part.json").is_some());
            assert!(find_node(&tree, "assemblies/悬挂总成.assembly.json").is_some());

            state
                .switch_project(&seed_id)
                .expect("seeded project exists");
            assert_eq!(
                state.snapshot_data().expect("snapshot").active_project_id,
                seed_id
            );
            seed_id
        }; // drop the first AppState and reload from disk

        let reloaded = bootstrap_temp(&dir);
        let snapshot = reloaded.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects.len(), 2);
        assert_eq!(
            snapshot.active_project_id, seed_id,
            "active project selection must persist"
        );
        let created = snapshot
            .projects
            .iter()
            .find(|project| project.name == "新项目")
            .expect("created project persisted");
        assert_eq!(created.parts.len(), 1);
        assert_eq!(created.parts[0].name, "悬挂摆臂");
        assert_eq!(created.assemblies.len(), 1);
        assert_eq!(created.assemblies[0].name, "悬挂总成");
        assert_eq!(snapshot.plugins.len(), 1);
        assert_eq!(snapshot.plugins[0].manifest.id, "d2e.demo");
    }

    #[test]
    fn create_project_from_template_persists_and_reopens_the_sample() {
        let dir = TempDir::new("template");
        let root = dir.workspace_path();
        let seed = {
            let state = bootstrap_temp(&dir);
            let seed = state.snapshot_data().expect("snapshot").projects[0].clone();
            let seed_id = seed.id.clone();

            state
                .create_project_from_template("  示例副本  ", ProjectTemplate::SampleAssembly)
                .expect("valid template project name");
            let snapshot = state.snapshot_data().expect("snapshot");
            assert_eq!(snapshot.projects.len(), 2);
            let created = snapshot
                .projects
                .iter()
                .find(|project| project.id == snapshot.active_project_id)
                .expect("the created project is active");
            assert_eq!(created.id, "示例副本");
            assert_eq!(created.name, "示例副本");
            assert_ne!(created.id, seed_id);
            assert_eq!(created.parts.len(), 5);
            assert_eq!(created.assemblies.len(), 1);
            assert_eq!(created.parts, seed.parts);
            assert_eq!(created.assemblies, seed.assemblies);
            assert!(root.join("示例副本/project.json").is_file());
            assert!(root.join("示例副本/parts/底盘/part.json").is_file());
            assert!(root
                .join("示例副本/assemblies/底盘总成.assembly.json")
                .is_file());
            let project_json: serde_json::Value = serde_json::from_slice(
                &fs::read(root.join("示例副本/project.json")).expect("project.json"),
            )
            .expect("project JSON");
            assert_eq!(project_json["name"], "示例副本");
            assert_eq!(project_json["nextId"], 13);

            // Later additions continue after every copied id.
            state.create_part("复开后新增").expect("valid part name");
            let after = state.snapshot_data().expect("snapshot");
            let created = after
                .projects
                .iter()
                .find(|project| project.id == "示例副本")
                .expect("created project");
            assert_eq!(created.parts.len(), 6);
            assert_eq!(created.parts[5].id, "part-0013");
            seed
        }; // drop the AppState and reopen the workspace from disk

        let reopened = bootstrap_temp(&dir);
        let snapshot = reopened.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects.len(), 2);
        assert_eq!(snapshot.active_project_id, "示例副本");
        let created = snapshot
            .projects
            .iter()
            .find(|project| project.id == "示例副本")
            .expect("the template project persisted");
        assert_eq!(created.name, "示例副本");
        assert_eq!(created.parts.len(), 6);
        assert_eq!(created.parts[0].id, "part-0001");
        assert_eq!(created.parts[5].id, "part-0013");
        assert_eq!(created.parts[5].name, "复开后新增");
        assert_eq!(created.parts[..5], seed.parts[..]);
        assert_eq!(created.assemblies, seed.assemblies);
        assert!(find_node(&snapshot.files, "parts/底盘/part.json").is_some());
        assert!(find_node(&snapshot.files, "assemblies/底盘总成.assembly.json").is_some());
        // The built-in sample keeps its own counter and content.
        let original = snapshot
            .projects
            .iter()
            .find(|project| project.id == seed.id)
            .expect("seed persisted");
        assert_eq!(original.parts, seed.parts);
        assert_eq!(original.assemblies, seed.assemblies);
        let seed_json: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join(&seed.id).join("project.json")).expect("seed project.json"),
        )
        .expect("seed JSON");
        assert_eq!(seed_json["nextId"], 13);
    }

    #[test]
    fn create_project_from_template_validates_names_and_supports_empty() {
        let dir = TempDir::new("template-errors");
        let root = dir.workspace_path();
        let state = bootstrap_temp(&dir);
        let before = state.snapshot_data().expect("snapshot");
        let before_files = disk_image(&root);
        let before_session = fs::read(dir.session_path()).expect("session");

        let blank = state
            .create_project_from_template("   ", ProjectTemplate::SampleAssembly)
            .expect_err("blank names are rejected");
        assert_eq!(blank.code, "invalid_project_name");
        let duplicate = state
            .create_project_from_template("遥控车底盘", ProjectTemplate::SampleAssembly)
            .expect_err("duplicate names are rejected");
        assert_eq!(duplicate.code, "duplicate_project_name");
        let too_long = "零".repeat(d2e_core::MAX_PROJECT_NAME_CHARS + 1);
        let too_long_error = state
            .create_project_from_template(&too_long, ProjectTemplate::SampleAssembly)
            .expect_err("too-long names are rejected");
        assert_eq!(too_long_error.code, "project_name_too_long");
        assert_eq!(
            state
                .create_project_from_template("遥控车底盘", ProjectTemplate::Empty)
                .expect_err("duplicate names are rejected for the empty template too")
                .code,
            "duplicate_project_name"
        );

        assert_eq!(state.snapshot_data().expect("snapshot"), before);
        assert_eq!(disk_image(&root), before_files);
        assert_eq!(
            fs::read(dir.session_path()).expect("session"),
            before_session,
            "rejected template projects write nothing"
        );

        state
            .create_project_from_template("空模板", ProjectTemplate::Empty)
            .expect("valid empty template");
        let snapshot = state.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects.len(), 2);
        assert_eq!(snapshot.active_project_id, "空模板");
        let created = snapshot
            .projects
            .iter()
            .find(|project| project.id == "空模板")
            .expect("the empty project was created");
        assert_eq!(created.name, "空模板");
        assert!(created.parts.is_empty());
        assert!(created.assemblies.is_empty());
        assert!(find_node(&snapshot.files, "project.json").is_some());
        assert!(root.join("空模板/project.json").is_file());
        let empty_json: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join("空模板/project.json")).expect("project.json"),
        )
        .expect("JSON");
        assert_eq!(empty_json["nextId"], 1);
    }

    #[test]
    fn ensure_project_switches_only_when_needed_and_rejects_unknown_ids() {
        let dir = TempDir::new("ensure-project");
        let state = bootstrap_temp(&dir);
        let seed_id = state.snapshot_data().expect("snapshot").active_project_id;
        state.create_project("甲项目").expect("create A");
        state.create_project("乙项目").expect("create B");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "乙项目"
        );

        // Already active: succeeds without touching session.json. Replacing
        // the file with invalid content makes a rewrite observable.
        fs::write(dir.session_path(), b"not a session").expect("corrupt session marker");
        state.ensure_project("乙项目").expect("already active");
        assert_eq!(
            fs::read(dir.session_path()).expect("session"),
            b"not a session",
            "an already-active project must not rewrite session.json"
        );

        // A different known project is switched to and persisted.
        state.ensure_project(&seed_id).expect("switch to seed");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            seed_id
        );
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("a switch writes a valid session");
        assert_eq!(session["activeProjectId"], seed_id);
        state.ensure_project("甲项目").expect("switch to A");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "甲项目"
        );

        // Unknown ids keep the current selection and the domain error code.
        let error = state
            .ensure_project("没有这个项目")
            .expect_err("unknown project ids are rejected");
        assert_eq!(error.code, "project_not_found");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "甲项目"
        );
    }

    #[test]
    fn with_project_holds_the_workspace_lock_against_a_ui_switch() {
        use std::sync::mpsc;

        let dir = TempDir::new("scoped-lock");
        let state = bootstrap_temp(&dir);
        state.create_project("项目A").expect("create A");
        state.create_part("A 零件").expect("part in A");
        state.create_project("项目B").expect("create B");
        state.create_part("B 零件").expect("part in B");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目B"
        );

        // Start a scoped operation that selects A, then pauses while holding
        // the one workspace guard, exactly like an automation route between
        // target selection and its write.
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let scoped = {
            let state = state.clone();
            std::thread::spawn(move || {
                state.with_project(Some("项目A"), |workspace| {
                    entered_tx.send(()).expect("signal scoped entry");
                    let _ = release_rx.recv();
                    workspace.create_part("scoped 写入")?;
                    Ok(())
                })
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the scoped operation reached its action");

        // A Tauri switch_project issued right now has to wait for the scoped
        // operation to finish; it cannot slip between selection and the write.
        let (switched_tx, switched_rx) = mpsc::channel::<Result<(), ApiError>>();
        let ui = {
            let state = state.clone();
            std::thread::spawn(move || {
                switched_tx
                    .send(state.switch_project("项目B"))
                    .expect("send UI switch result");
            })
        };
        assert!(
            switched_rx
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "the UI switch must block on the workspace lock held by the scoped operation"
        );
        release_tx.send(()).expect("release the scoped operation");
        scoped
            .join()
            .expect("scoped thread")
            .expect("scoped write succeeds");
        switched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the UI switch completes after release")
            .expect("the UI switch succeeds");
        ui.join().expect("UI thread");

        let snapshot = state.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.active_project_id, "项目B");
        let project_a = snapshot
            .projects
            .iter()
            .find(|project| project.id == "项目A")
            .expect("A");
        let project_b = snapshot
            .projects
            .iter()
            .find(|project| project.id == "项目B")
            .expect("B");
        assert_eq!(
            project_a
                .parts
                .iter()
                .map(|part| part.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A 零件", "scoped 写入"]
        );
        assert_eq!(
            project_b
                .parts
                .iter()
                .map(|part| part.name.as_str())
                .collect::<Vec<_>>(),
            vec!["B 零件"],
            "the UI switch did not redirect the scoped write into B"
        );
    }

    #[test]
    fn scoped_generate_saves_the_script_in_the_selected_project_only() {
        let dir = TempDir::new("scoped-generate");
        let root = dir.workspace_path();
        let state = bootstrap_temp(&dir);
        // The seed, A and B all own a part with id `part-0001`; each project
        // allocates its own ids. B is active before the scoped call.
        for (project, part) in [("项目A", "PartA"), ("项目B", "PartB")] {
            state.create_project(project).expect("create project");
            state.create_part(part).expect("create part");
        }
        state.switch_project("项目B").expect("switch to B");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目B"
        );

        let script = "units(\"mm\")\nbroken = = box(";
        let result = tauri::async_runtime::block_on(
            state.generate_part_geometry_scoped(Some("项目A"), || {
                Ok(("part-0001".to_owned(), script.to_owned()))
            }),
        );
        // The script is saved before Sculta runs, so the call itself may fail
        // (missing binary or a compile error); the save target is observable.
        assert!(
            result.is_err(),
            "the deliberately broken script cannot generate geometry"
        );
        assert_eq!(
            fs::read_to_string(root.join("项目A/parts/PartA/model.sculta"))
                .expect("A's script was saved"),
            script
        );
        assert!(
            !root.join("项目B/parts/PartB/model.sculta").exists(),
            "B must not receive the script written for a project-A call"
        );
        assert!(
            !root.join("遥控车底盘/parts/底盘/model.sculta").exists(),
            "the seed project must not receive the script either"
        );
        assert!(
            !root.join("项目A/geometry/PartA/geometry.json").exists(),
            "a failed Sculta run must not publish geometry"
        );
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目A",
            "the scoped call leaves its target project active"
        );
    }

    #[test]
    fn reload_rescans_external_changes_and_rebuilds_the_active_project_tree() {
        let dir = TempDir::new("reload");
        let root = dir.workspace_path();
        let state = bootstrap_temp(&dir);
        let before = state.snapshot_data().expect("snapshot");
        assert_eq!(before.active_project_id, "遥控车底盘");
        assert_eq!(before.projects_root, root.to_string_lossy());

        // External additions while the app is running: an unknown file in the
        // active project and a copied project folder (whose id becomes the new
        // folder name).
        copy_dir_all(&root.join("遥控车底盘"), &root.join("外部项目"));
        fs::write(root.join("遥控车底盘/外部笔记.txt"), b"hello").expect("write external file");

        // Other commands read the in-memory workspace, so the project list is
        // stale until a refresh; the file tree, however, is always scanned
        // from the active project folder on disk.
        let unchanged = state.snapshot_data().expect("snapshot");
        assert_eq!(unchanged.projects.len(), 1);
        assert!(
            find_node(&unchanged.files, "外部笔记.txt").is_some(),
            "the tree comes from the real folder, not from memory"
        );

        // The refresh path rescans disk and rebuilds the tree.
        state.reload_workspace().expect("rescan succeeds");
        let after = state.snapshot_data().expect("snapshot");
        assert_eq!(after.projects.len(), 2);
        assert_eq!(after.active_project_id, "遥控车底盘");
        let note = find_node(&after.files, "外部笔记.txt").expect("externally added file listed");
        assert_eq!(note.kind, d2e_core::ProjectFileKind::File);
        assert!(note.entity_id.is_none());
        assert!(note.children.is_empty());
        let copied = after
            .projects
            .iter()
            .find(|project| project.id == "外部项目")
            .expect("copied project is a new project id");
        assert_eq!(copied.name, "遥控车底盘");
        assert_eq!(copied.parts.len(), 5);
        assert_eq!(
            copied.parts[0].id, "part-0001",
            "internal ids are not rewritten"
        );

        // Switching returns the snapshot of the new active project with its
        // own tree rebuilt from its folder.
        state
            .switch_project("外部项目")
            .expect("switch to the externally copied project");
        let switched = state.snapshot_data().expect("snapshot");
        assert_eq!(switched.active_project_id, "外部项目");
        assert_eq!(switched.files, before.files);
        assert!(find_node(&switched.files, "外部笔记.txt").is_none());

        // External deletion of the active project: refresh falls back to the
        // remaining project and rebuilds the tree.
        fs::remove_dir_all(root.join("外部项目")).expect("delete active folder externally");
        state
            .reload_workspace()
            .expect("rescan after external deletion");
        let fallback = state.snapshot_data().expect("snapshot");
        assert_eq!(fallback.active_project_id, "遥控车底盘");
        assert_eq!(fallback.projects.len(), 1);
        assert!(find_node(&fallback.files, "外部笔记.txt").is_some());
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("session JSON");
        assert_eq!(session["activeProjectId"], "遥控车底盘");
    }

    #[test]
    fn bad_input_returns_typed_errors_and_leaves_snapshot_and_file_untouched() {
        let dir = TempDir::new("bad-input");
        let path = dir.workspace_path();
        let state = bootstrap_temp(&dir);
        let before = state.snapshot_data().expect("snapshot");
        let before_files = disk_image(&path);

        let empty = state
            .create_project("   ")
            .expect_err("blank names are rejected");
        assert_eq!(empty.code, "invalid_project_name");
        assert!(!empty.message.is_empty());

        let duplicate = state
            .create_project("遥控车底盘")
            .expect_err("duplicate names are rejected");
        assert_eq!(duplicate.code, "duplicate_project_name");

        let missing = state
            .switch_project("project-9999")
            .expect_err("unknown ids are rejected");
        assert_eq!(missing.code, "project_not_found");

        let empty_part = state
            .create_part(" \t ")
            .expect_err("blank part names are rejected");
        assert_eq!(empty_part.code, "invalid_part_name");
        assert!(!empty_part.message.is_empty());
        let duplicate_part = state
            .create_part("底盘")
            .expect_err("duplicate part names are rejected");
        assert_eq!(duplicate_part.code, "duplicate_part_name");
        let empty_assembly = state
            .create_assembly("")
            .expect_err("blank assembly names are rejected");
        assert_eq!(empty_assembly.code, "invalid_assembly_name");
        let duplicate_assembly = state
            .create_assembly("底盘总成")
            .expect_err("duplicate assembly names are rejected");
        assert_eq!(duplicate_assembly.code, "duplicate_assembly_name");

        assert_eq!(state.snapshot_data().expect("snapshot"), before);
        assert_eq!(
            disk_image(&path),
            before_files,
            "rejected commands must not rewrite any project file"
        );
    }

    #[test]
    fn corrupt_legacy_workspace_is_reported_preserved_and_the_root_is_seeded() {
        let dir = TempDir::new("corrupt");
        let path = dir.workspace_path();
        let legacy = dir.legacy_path();
        fs::create_dir_all(legacy.parent().expect("parent")).expect("create app data dir");
        let corrupt = b"{ definitely not json".to_vec();
        fs::write(&legacy, &corrupt).expect("write corrupt legacy workspace");

        let (state, warning) =
            bootstrap_at(&path).expect("corrupt legacy workspace falls back to the seed");
        let warning = warning.expect("the skipped legacy file must be reported to the host");
        assert!(warning.message.contains("workspace.json"));
        assert!(
            warning.message.contains("无法迁移") || warning.message.contains("无法读取"),
            "unexpected warning: {}",
            warning.message
        );
        assert!(warning.backup_path.is_none());
        assert_eq!(
            fs::read(&legacy).expect("legacy file is left untouched"),
            corrupt
        );
        assert!(!dir.app_data().join("workspace.json.migrated.bak").exists());
        let snapshot = state.snapshot_data().expect("snapshot");
        assert_eq!(snapshot.projects.len(), 1);
        assert_eq!(snapshot.projects[0].name, "遥控车底盘");
        assert!(path.join("遥控车底盘/project.json").is_file());

        // Now that the root has a valid project, the legacy file is never
        // examined again and no warning is produced.
        drop(state);
        let (reloaded, warning) = bootstrap_at(&path).expect("reopens");
        assert!(warning.is_none());
        assert_eq!(
            reloaded.snapshot_data().expect("snapshot").projects.len(),
            1
        );
        assert_eq!(fs::read(&legacy).expect("legacy still untouched"), corrupt);
    }

    #[test]
    fn snapshot_serializes_with_camel_case_keys() {
        let dir = TempDir::new("camel-case");
        let state = bootstrap_temp(&dir);
        let value = serde_json::to_value(state.snapshot_data().expect("snapshot"))
            .expect("snapshot is serializable");

        assert!(value.get("activeProjectId").is_some());
        assert!(value.get("active_project_id").is_none());
        assert_eq!(value["geometries"], serde_json::json!([]));
        assert_eq!(
            value["projectsRoot"],
            serde_json::json!(dir.workspace_path().to_string_lossy())
        );
        assert!(value.get("projects_root").is_none());
        let files = value["files"].as_array().expect("files array");
        let names: Vec<&str> = files
            .iter()
            .map(|node| node["path"].as_str().expect("path"))
            .collect();
        assert_eq!(
            names,
            vec![
                "assemblies",
                "drawings",
                "exports",
                "geometry",
                "history",
                "parts",
                "project.json"
            ]
        );
        let part = &files[5]["children"][0]["children"][0];
        assert_eq!(part["name"], "part.json");
        assert_eq!(part["path"], "parts/底盘/part.json");
        assert_eq!(part["kind"], "part");
        assert_eq!(part["entityId"], "part-0001");
        assert_eq!(part["children"], serde_json::json!([]));
        let assembly = &files[0]["children"][0];
        assert_eq!(assembly["kind"], "assembly");
        assert_eq!(assembly["entityId"], "assembly-0006");
        // Folders and plain files omit entityId but always carry children.
        assert!(files[4].get("entityId").is_none());
        assert_eq!(files[4]["children"], serde_json::json!([]));
        assert!(files[4].get("entity_id").is_none());
        let project_json = &files[6];
        assert_eq!(project_json["kind"], "file");
        assert!(project_json.get("entityId").is_none());
        assert_eq!(project_json["children"], serde_json::json!([]));
        assert!(part.get("entity_id").is_none());
        assert_eq!(value["projects"][0]["name"], "遥控车底盘");
        let assembly = &value["projects"][0]["assemblies"][0];
        assert!(assembly.get("partIds").is_none());
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
        assert_eq!(assembly["instances"][0]["fixed"], true);
        assert_eq!(
            assembly["instances"][0]["transform"]["rotation"],
            serde_json::json!([0.0, 0.0, 0.0, 1.0])
        );
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(1));
        assert_eq!(assembly["constraints"][0]["kind"], "faceCoincident");
        assert!(assembly["constraints"][0].get("aInstanceId").is_some());
        assert!(value["projects"][0]["parts"][0]["anchors"].is_array());
        assert_eq!(value["plugins"][0]["manifest"]["id"], "d2e.demo");
        assert!(value["plugins"][0]["contributions"][0]
            .get("kind")
            .is_some());
    }

    #[test]
    fn startup_errors_are_typed_instead_of_panicking() {
        let dir = TempDir::new("startup-error");
        let blocker = dir.path.join("regular-file");
        fs::write(&blocker, b"not a directory").expect("write blocker");

        let error = AppState::bootstrap(
            blocker.join("3D2Everything"),
            blocker.join("session.json"),
            blocker.join(WORKSPACE_FILE_NAME),
        )
        .err()
        .expect("a workspace below a regular file cannot start");
        let message = error.to_string();
        assert!(
            message.contains("failed to open the workspace"),
            "unexpected message: {message}"
        );
        assert!(error.source().is_some());
        assert_eq!(
            fs::read(&blocker).expect("blocker untouched"),
            b"not a directory"
        );
    }

    #[test]
    fn a_poisoned_lock_becomes_a_typed_error_instead_of_a_panic() {
        let dir = TempDir::new("poison");
        let state = Arc::new(bootstrap_temp(&dir));
        let poisoned = Arc::clone(&state);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.workspace.lock().expect("first lock");
            panic!("intentionally poison the mutex for this test");
        })
        .join();

        let error = state
            .snapshot_data()
            .expect_err("a poisoned lock must map to an error");
        assert_eq!(error.code, "state_unavailable");
        assert!(!error.message.is_empty());

        let error = state
            .create_part("悬挂摆臂")
            .expect_err("mutations must also report the poisoned lock");
        assert_eq!(error.code, "state_unavailable");
    }

    #[test]
    fn assembly_mutations_flow_through_app_state_with_typed_errors() {
        let dir = TempDir::new("assembly");
        let path = dir.workspace_path();
        let state = bootstrap_temp(&dir);
        let before = state.snapshot_data().expect("snapshot");
        let assembly = before.projects[0].assemblies[0].clone();
        let assembly_id = assembly.id.clone();
        let parts = before.projects[0].parts.clone();
        let chassis_id = assembly.instances[0].id.clone();
        let tray_id = assembly.instances[1].id.clone();

        state
            .add_assembly_instance(&assembly_id, &parts[4].id)
            .expect("add a wheel instance");
        let snapshot = state.snapshot_data().expect("snapshot");
        let assembly = &snapshot.projects[0].assemblies[0];
        assert_eq!(assembly.instances.len(), 6);
        let new_instance = assembly.instances.last().expect("new instance").clone();
        assert_eq!(new_instance.part_id, parts[4].id);
        assert!(!new_instance.fixed);
        assert_eq!(new_instance.transform.translation, [200.0, 0.0, 0.0]);

        state
            .set_instance_transform(
                &assembly_id,
                &new_instance.id,
                [1.0, 2.0, 3.0],
                [0.0, 0.0, 0.0, 2.0],
            )
            .expect("normalized transform is accepted");
        let after = state.snapshot_data().expect("snapshot");
        let placed = after.projects[0].assemblies[0]
            .instances
            .iter()
            .find(|instance| instance.id == new_instance.id)
            .expect("instance persists");
        assert_eq!(placed.transform.translation, [1.0, 2.0, 3.0]);
        assert_eq!(placed.transform.rotation, [0.0, 0.0, 0.0, 1.0]);

        let error = state
            .set_instance_transform(
                &assembly_id,
                &new_instance.id,
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 0.0],
            )
            .expect_err("zero quaternion is rejected");
        assert_eq!(error.code, "invalid_transform");
        assert!(error.message.contains("四元数"));

        let error = state
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &chassis_id,
                "top",
                &tray_id,
                "bottom",
                3.0,
            )
            .expect_err("a parallel constraint is a cycle");
        assert_eq!(error.code, "constraint_conflict");
        assert!(!error.message.is_empty());
        let error = state
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &chassis_id,
                "top",
                &tray_id,
                "bottom",
                f64::NAN,
            )
            .expect_err("non-finite offset is rejected");
        assert_eq!(error.code, "invalid_constraint");
        let error = state
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::Coaxial,
                &chassis_id,
                "axis-z",
                &new_instance.id,
                "top",
                0.0,
            )
            .expect_err("a face anchor is wrong for a coaxial constraint");
        assert_eq!(error.code, "invalid_constraint");
        assert_eq!(
            state.snapshot_data().expect("snapshot"),
            after,
            "rejected commands must not change the snapshot"
        );

        state
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::Coaxial,
                &chassis_id,
                "axis-x",
                &new_instance.id,
                "axis-x",
                60.0,
            )
            .expect("add a coaxial constraint");
        let snapshot = state.snapshot_data().expect("snapshot");
        let assembly = &snapshot.projects[0].assemblies[0];
        assert_eq!(assembly.constraints.len(), 2);
        let added = assembly.constraints.last().expect("new constraint").clone();
        assert_eq!(added.kind, ConstraintKind::Coaxial);
        let placed = assembly
            .instances
            .iter()
            .find(|instance| instance.id == new_instance.id)
            .expect("instance");
        assert_eq!(placed.transform.translation, [60.0, 0.0, 0.0]);

        state
            .remove_assembly_constraint(&assembly_id, &added.id)
            .expect("remove the constraint");
        let snapshot = state.snapshot_data().expect("snapshot");
        let assembly = &snapshot.projects[0].assemblies[0];
        assert_eq!(assembly.constraints.len(), 1);
        let placed = assembly
            .instances
            .iter()
            .find(|instance| instance.id == new_instance.id)
            .expect("instance");
        assert_eq!(
            placed.transform.translation,
            [60.0, 0.0, 0.0],
            "removing a constraint leaves transforms where they are"
        );

        state
            .remove_assembly_instance(&assembly_id, &new_instance.id)
            .expect("remove the instance");
        let after = state.snapshot_data().expect("snapshot");
        assert_eq!(after.projects[0].assemblies[0].instances.len(), 5);
        assert_eq!(after.projects[0].assemblies[0].constraints.len(), 1);
        let error = state
            .remove_assembly_instance(&assembly_id, &new_instance.id)
            .expect_err("a removed instance cannot be removed again");
        assert_eq!(error.code, "instance_not_found");

        let reloaded = bootstrap_temp(&dir);
        assert_eq!(reloaded.snapshot_data().expect("snapshot"), after);
        assert!(path.exists(), "the workspace file still exists");
    }

    #[test]
    fn dsh_presence_is_shared_and_expires_after_the_ttl() {
        let dir = TempDir::new("dsh-presence");
        let state = bootstrap_temp(&dir);

        // Never seen: not connected, no age, and the UI wire shape is camelCase.
        assert_eq!(DSH_TTL, Duration::from_secs(6));
        let never = state.dsh_status();
        assert_eq!(
            never,
            DshStatus {
                connected: false,
                last_seen_ago_ms: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&never).expect("status JSON"),
            serde_json::json!({ "connected": false, "lastSeenAgoMs": null })
        );

        // A heartbeat stored behind the shared Arc is visible through clones,
        // and the JSON shape matches what `get_dsh_status` returns.
        state.set_dsh_last_seen_for_tests(Some(Instant::now()));
        let clone = state.clone();
        let fresh = clone.dsh_status();
        assert!(fresh.connected);
        let age = fresh.last_seen_ago_ms.expect("age after a heartbeat");
        assert_eq!(
            serde_json::to_value(&fresh).expect("status JSON"),
            serde_json::json!({ "connected": true, "lastSeenAgoMs": age })
        );
        assert!(state.dsh_status().connected, "presence is shared state");

        // Age is measured from the heartbeat; it stays connected while strictly
        // younger than the TTL and expires at the TTL boundary.
        let t0 = Instant::now();
        state.set_dsh_last_seen_for_tests(Some(t0));
        assert_eq!(
            state.dsh_status_at(t0 + Duration::from_millis(250)),
            DshStatus {
                connected: true,
                last_seen_ago_ms: Some(250),
            }
        );
        assert_eq!(
            state.dsh_status_at(t0 + DSH_TTL),
            DshStatus {
                connected: false,
                last_seen_ago_ms: Some(DSH_TTL.as_millis() as u64),
            }
        );
        let expired = state.dsh_status_at(t0 + DSH_TTL + Duration::from_millis(1_500));
        assert_eq!(
            expired,
            DshStatus {
                connected: false,
                last_seen_ago_ms: Some(DSH_TTL.as_millis() as u64 + 1_500),
            }
        );

        // mark_dsh_seen refreshes the timestamp used by every clone.
        state.mark_dsh_seen();
        let refreshed = state.dsh_status();
        assert!(refreshed.connected);
        assert!(refreshed.last_seen_ago_ms.is_some());
        let after_latest = state.dsh_status_at(Instant::now() + DSH_TTL);
        assert_eq!(
            after_latest.connected, false,
            "the TTL runs from the latest heartbeat"
        );
    }

    fn bundled_sculta_binary() -> Option<PathBuf> {
        let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tools/sculta/extracted/sculta.exe");
        candidate.is_file().then_some(candidate)
    }

    fn chassis_script_text() -> String {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/sculta/chassis.sculta");
        fs::read_to_string(&path).expect("read chassis fixture")
    }

    #[test]
    fn geometry_pipeline_generates_reads_rebuilds_and_exports_in_temp_projects() {
        let Some(binary) = bundled_sculta_binary() else {
            eprintln!("skipping host Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("sculta-pipeline");
        let root = dir.workspace_path();
        let mut state = bootstrap_temp(&dir);
        state.set_sculta_binary_for_tests(&binary);
        let project_dir = root.join("遥控车底盘");
        let part_dir = project_dir.join("parts/底盘");
        let script_path = part_dir.join("model.sculta");
        let geometry_dir = project_dir.join("geometry/底盘");
        let metadata_path = geometry_dir.join("geometry.json");
        let glb_path = geometry_dir.join("model.glb");
        let preview_path = geometry_dir.join("model.png");

        // Fresh seeded part: no script, no geometry, read-only commands typed.
        assert_eq!(
            state
                .load_part_script("part-0001")
                .expect("load empty script"),
            ""
        );
        assert_eq!(
            state
                .load_part_script("part-9999")
                .expect_err("unknown parts are rejected")
                .code,
            "part_not_found"
        );
        assert_eq!(
            state
                .read_part_glb("part-0001")
                .expect_err("no geometry yet")
                .code,
            "part_geometry_not_found"
        );
        assert_eq!(
            state
                .read_part_glb("part-9999")
                .expect_err("unknown parts are rejected")
                .code,
            "part_not_found"
        );
        assert_eq!(
            state
                .read_part_glb("part-0002")
                .expect_err("other parts have no geometry")
                .code,
            "part_geometry_not_found"
        );
        let no_script_export = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0002".into(), "stl".into()),
        )
        .expect_err("a part without a saved script cannot export");
        assert_eq!(no_script_export.code, "part_geometry_not_found");
        assert!(state
            .snapshot_data()
            .expect("snapshot")
            .geometries
            .is_empty());

        // Empty, oversize and unknown-part requests never write a script.
        for blank in ["", "  \r\n\t "] {
            let error = tauri::async_runtime::block_on(
                state.generate_part_geometry("part-0001".into(), blank.into()),
            )
            .expect_err("blank script is rejected");
            assert_eq!(error.code, "invalid_sculta_script");
            assert!(!error.message.is_empty());
        }
        let oversize = tauri::async_runtime::block_on(state.generate_part_geometry(
            "part-0001".into(),
            "x".repeat(d2e_core::MAX_SCULTA_SCRIPT_BYTES + 1),
        ))
        .expect_err("oversize script is rejected");
        assert_eq!(oversize.code, "invalid_sculta_script");
        assert!(!script_path.exists(), "rejected scripts must not be saved");
        let unknown_part = tauri::async_runtime::block_on(
            state.generate_part_geometry("part-9999".into(), "box(1,1,1)".into()),
        )
        .expect_err("unknown part is rejected");
        assert_eq!(unknown_part.code, "part_not_found");

        // Run the known-valid chassis recipe through the real pinned binary.
        let script = chassis_script_text();
        tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), format!("  \n{script}\n ")),
        )
        .expect("chassis generates");
        assert_eq!(
            state
                .load_part_script("part-0001")
                .expect("load saved script"),
            script.trim()
        );
        assert_eq!(
            fs::read_to_string(&script_path).expect("saved script"),
            script.trim()
        );

        let snapshot = state.snapshot_data().expect("snapshot after generate");
        assert_eq!(snapshot.geometries.len(), 1);
        let view = snapshot.geometries[0].clone();
        assert_eq!(view.part_id, "part-0001");
        assert_eq!(view.glb, "geometry/底盘/model.glb");
        assert_eq!(view.preview.as_deref(), Some("geometry/底盘/model.png"));
        assert_eq!(view.script_path, "parts/底盘/model.sculta");
        assert!(view.watertight);
        assert_eq!(view.triangles, 372);
        assert_eq!(view.vertices, 184);
        assert_eq!(view.faces, 280);
        assert_eq!(view.size, Some([96.0, 58.0, 4.0]));
        assert!((view.volume.expect("volume") - 21_794.514_986_908_41).abs() < 0.01);
        assert_eq!(view.sculta_version, "0.5.0");
        assert!(view.warnings.is_empty(), "warnings: {:?}", view.warnings);

        // Generated files are present on disk and in the fresh scanned tree.
        let metadata_bytes = fs::read(&metadata_path).expect("geometry.json written");
        let metadata: serde_json::Value =
            serde_json::from_slice(&metadata_bytes).expect("geometry.json is JSON");
        assert_eq!(metadata["formatVersion"], 1);
        assert_eq!(metadata["partId"], "part-0001");
        assert_eq!(metadata["glb"], "model.glb");
        assert_eq!(metadata["preview"], "model.png");
        assert_eq!(metadata["scultaVersion"], "0.5.0");
        assert!(metadata["scriptHash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty()));
        assert_eq!(metadata["watertight"], true);
        assert_eq!(metadata["triangles"], 372);
        assert_eq!(metadata["vertices"], 184);
        assert_eq!(metadata["faces"], 280);
        assert!(metadata["volume"].is_number());
        assert_eq!(metadata["size"], serde_json::json!([96.0, 58.0, 4.0]));
        assert_eq!(metadata["warnings"], serde_json::json!([]));
        assert!(metadata.get("format_version").is_none());
        assert!(metadata.get("part_id").is_none());
        assert!(metadata.get("script_hash").is_none());

        let glb = fs::read(&glb_path).expect("model.glb written");
        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
            glb.len()
        );
        let preview = fs::read(&preview_path).expect("model.png written");
        assert!(preview.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert_eq!(state.read_part_glb("part-0001").expect("read GLB"), glb);
        for path in [
            "geometry/底盘/geometry.json",
            "geometry/底盘/model.glb",
            "geometry/底盘/model.png",
            "parts/底盘/model.sculta",
        ] {
            let node = find_node(&snapshot.files, path)
                .unwrap_or_else(|| panic!("missing tree node {path}"));
            assert_eq!(node.kind, d2e_core::ProjectFileKind::File, "node {path}");
        }

        // Snapshot JSON shape: camelCase geometry view with all contract keys.
        let snapshot_json = serde_json::to_value(&snapshot).expect("snapshot serializes");
        let geometry_json = &snapshot_json["geometries"][0];
        for key in [
            "partId",
            "glb",
            "preview",
            "scriptPath",
            "watertight",
            "triangles",
            "vertices",
            "faces",
            "volume",
            "size",
            "scultaVersion",
            "warnings",
        ] {
            assert!(
                geometry_json.get(key).is_some(),
                "missing geometry key {key}: {geometry_json}"
            );
        }
        assert!(geometry_json.get("part_id").is_none());
        assert!(geometry_json.get("script_path").is_none());
        assert_eq!(geometry_json["glb"], "geometry/底盘/model.glb");
        assert_eq!(geometry_json["scriptPath"], "parts/底盘/model.sculta");

        // Exports use the saved script and return absolute path + relativePath.
        let stl = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0001".into(), "stl".into()),
        )
        .expect("export STL");
        assert_eq!(stl.format, "stl");
        assert_eq!(stl.relative_path, "exports/底盘.stl");
        let stl_path = project_dir.join("exports/底盘.stl");
        assert_eq!(PathBuf::from(stl.path.as_str()), stl_path);
        assert!(Path::new(stl.path.as_str()).is_absolute());
        assert!(stl.bytes > 0);
        assert_eq!(
            fs::metadata(&stl_path).expect("STL exists").len(),
            stl.bytes
        );
        let stl_json = serde_json::to_value(&stl).expect("export serializes");
        assert_eq!(stl_json["format"], "stl");
        assert_eq!(stl_json["relativePath"], "exports/底盘.stl");
        assert_eq!(stl_json["bytes"], stl.bytes);
        assert!(stl_json["path"].is_string());
        assert!(stl_json.get("relative_path").is_none());

        let three_mf = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0001".into(), "3mf".into()),
        )
        .expect("export 3MF");
        assert_eq!(three_mf.format, "3mf");
        assert_eq!(three_mf.relative_path, "exports/底盘.3mf");
        let three_mf_path = project_dir.join("exports/底盘.3mf");
        assert_eq!(PathBuf::from(three_mf.path.as_str()), three_mf_path);
        assert!(three_mf.bytes > 0);
        assert_eq!(
            fs::metadata(&three_mf_path).expect("3MF exists").len(),
            three_mf.bytes
        );
        assert!(fs::read(&three_mf_path)
            .expect("3MF bytes")
            .starts_with(b"PK\x03\x04"));
        let step = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0001".into(), "step".into()),
        )
        .expect("export STEP");
        assert_eq!(step.format, "step");
        assert_eq!(step.relative_path, "exports/底盘.step");
        assert!(step.bytes > 0);
        assert!(fs::read(project_dir.join("exports/底盘.step"))
            .expect("STEP bytes")
            .starts_with(b"ISO-10303-21;"));
        let glb_export = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0001".into(), "glb".into()),
        )
        .expect("export GLB");
        assert_eq!(glb_export.format, "glb");
        assert_eq!(glb_export.relative_path, "exports/底盘.glb");
        assert!(fs::read(project_dir.join("exports/底盘.glb"))
            .expect("GLB bytes")
            .starts_with(b"glTF"));
        let unknown_export = tauri::async_runtime::block_on(
            state.export_part_geometry("part-0001".into(), "obj".into()),
        )
        .expect_err("unknown export format is rejected");
        assert_eq!(unknown_export.code, "export_failed");
        assert!(!unknown_export.message.is_empty());

        // A restarted host rebuilds geometry only from disk metadata/files.
        drop(state);
        let mut reloaded = bootstrap_temp(&dir);
        reloaded.set_sculta_binary_for_tests(&binary);
        assert_eq!(
            reloaded
                .snapshot_data()
                .expect("reloaded snapshot")
                .geometries,
            vec![view.clone()]
        );

        // Invalid/missing metadata is skipped without deleting artifacts, and
        // export works from the saved script even without geometry.json.
        let saved_metadata = fs::read(&metadata_path).expect("metadata exists");
        fs::write(&metadata_path, b"{ definitely not geometry metadata").expect("corrupt metadata");
        let broken_snapshot = reloaded
            .snapshot_data()
            .expect("snapshot despite bad metadata");
        assert!(broken_snapshot.geometries.is_empty());
        assert!(glb_path.is_file());
        assert!(preview_path.is_file());
        assert_eq!(
            reloaded
                .read_part_glb("part-0001")
                .expect_err("bad metadata")
                .code,
            "part_geometry_not_found"
        );
        let exported_without_metadata = tauri::async_runtime::block_on(
            reloaded.export_part_geometry("part-0001".into(), "3mf".into()),
        )
        .expect("export does not require geometry.json");
        assert!(exported_without_metadata.bytes > 0);
        fs::remove_file(&metadata_path).expect("remove metadata");
        assert!(reloaded
            .snapshot_data()
            .expect("snapshot without metadata")
            .geometries
            .is_empty());
        fs::write(&metadata_path, saved_metadata).expect("restore metadata");
        assert_eq!(
            reloaded
                .snapshot_data()
                .expect("restored snapshot")
                .geometries,
            vec![view]
        );
    }

    #[test]
    fn exports_can_write_to_a_chosen_destination_directory() {
        let Some(binary) = bundled_sculta_binary() else {
            eprintln!("skipping host Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("export-destination");
        let root = dir.workspace_path();
        let mut state = bootstrap_temp(&dir);
        state.set_sculta_binary_for_tests(&binary);
        let script = chassis_script_text();
        tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), script.clone()),
        )
        .expect("seed part generates");

        let project_exports = root.join("遥控车底盘").join("exports");
        let part_destination = dir.path.join("chosen part exports");
        let part_export = tauri::async_runtime::block_on(state.export_part_geometry_to(
            "part-0001".into(),
            "stl".into(),
            Some(part_destination.clone()),
        ))
        .expect("export STL to a chosen destination");
        let part_path = PathBuf::from(&part_export.path);
        assert_eq!(part_path.parent(), Some(part_destination.as_path()));
        assert_eq!(part_export.format, "stl");
        assert!(part_path.is_file());
        assert!(part_export.relative_path.ends_with(".stl"));
        assert!(!part_export.relative_path.contains('/'));
        assert!(
            !project_exports.join(&part_export.relative_path).exists(),
            "a custom destination must not also write into the project exports folder"
        );

        let relative = tauri::async_runtime::block_on(state.export_part_geometry_to(
            "part-0001".into(),
            "stl".into(),
            Some(PathBuf::from("relative-destination")),
        ))
        .expect_err("relative export destinations are rejected");
        assert_eq!(relative.code, "invalid_export_destination");
        let file = dir.path.join("not-an-export-directory.txt");
        fs::write(&file, b"x").expect("write regular file");
        let not_a_folder = tauri::async_runtime::block_on(state.export_part_geometry_to(
            "part-0001".into(),
            "stl".into(),
            Some(file),
        ))
        .expect_err("file export destinations are rejected");
        assert_eq!(not_a_folder.code, "invalid_export_destination");

        // A project delivery ZIP uses the same chosen destination.
        state.create_project("导出测试").expect("create empty project");
        state.create_part("零件甲").expect("create part for export");
        let part_id = state
            .snapshot_data()
            .expect("snapshot")
            .projects
            .iter()
            .find(|project| project.id == "导出测试")
            .and_then(|project| project.parts.first())
            .map(|part| part.id.clone())
            .expect("created part exists");
        tauri::async_runtime::block_on(
            state.generate_part_geometry(part_id, script),
        )
        .expect("created part generates");
        let bundle_destination = dir.path.join("chosen bundle exports");
        let bundle = tauri::async_runtime::block_on(state.export_project_bundle_to(
            vec!["stl".into()],
            Some(bundle_destination.clone()),
        ))
        .expect("export project ZIP to a chosen destination");
        let bundle_path = PathBuf::from(&bundle.path);
        assert_eq!(bundle_path.parent(), Some(bundle_destination.as_path()));
        assert!(bundle_path.is_file());
        assert!(bundle_path.extension().is_some_and(|extension| extension == "zip"));
        assert!(!bundle.relative_path.contains('/'));
        assert!(
            !root
                .join("导出测试")
                .join("exports")
                .join(&bundle.relative_path)
                .exists(),
            "a custom destination must not also write the ZIP into project exports"
        );
    }

    #[test]
    fn failed_generation_keeps_previous_geometry_and_saves_the_edited_script() {
        let Some(binary) = bundled_sculta_binary() else {
            eprintln!("skipping host Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("sculta-failure");
        let root = dir.workspace_path();
        let mut state = bootstrap_temp(&dir);
        state.set_sculta_binary_for_tests(&binary);
        let project_dir = root.join("遥控车底盘");
        let script_path = project_dir.join("parts/底盘/model.sculta");
        let metadata_path = project_dir.join("geometry/底盘/geometry.json");
        let glb_path = project_dir.join("geometry/底盘/model.glb");
        let preview_path = project_dir.join("geometry/底盘/model.png");

        let chassis = chassis_script_text();
        tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), chassis.clone()),
        )
        .expect("chassis generates");
        let old_metadata = fs::read(&metadata_path).expect("metadata");
        let old_glb = fs::read(&glb_path).expect("glb");
        let old_preview = fs::read(&preview_path).expect("png");
        let old_view = state.snapshot_data().expect("snapshot").geometries[0].clone();
        assert_eq!(old_view.triangles, 372);

        // Two named solids: Sculta succeeds, host rejects and keeps old geometry.
        let two_parts =
            "units(\"mm\")\na = extrude2d(rect2d(20, 10), 2)\nb = extrude2d(rect2d(10, 10), 4)\n";
        let error = tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), two_parts.into()),
        )
        .expect_err("multi-solid output is rejected");
        assert_eq!(error.code, "sculta_invalid_geometry");
        assert!(
            error.message.contains("2 个实体"),
            "message: {}",
            error.message
        );
        assert_eq!(
            fs::read_to_string(&script_path).expect("edited script saved"),
            two_parts.trim()
        );
        assert_eq!(
            fs::read(&metadata_path).expect("metadata intact"),
            old_metadata
        );
        assert_eq!(fs::read(&glb_path).expect("glb intact"), old_glb);
        assert_eq!(
            fs::read(&preview_path).expect("preview intact"),
            old_preview
        );
        assert_eq!(
            state.snapshot_data().expect("snapshot").geometries,
            vec![old_view.clone()]
        );

        // Sculta compiler failure: concise readable message, script stays saved,
        // previous geometry/metadata stay intact.
        let broken = "units(\"mm\")\nblock = box(10, 10, 10";
        let error = tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), broken.into()),
        )
        .expect_err("syntax error is reported");
        assert_eq!(error.code, "sculta_evaluation_failed");
        assert!(
            error.message.contains("line") || error.message.contains("expected"),
            "message should preserve the compiler line: {}",
            error.message
        );
        assert!(error.message.chars().count() < 2500);
        assert_eq!(
            fs::read_to_string(&script_path).expect("broken script saved"),
            broken
        );
        assert_eq!(
            fs::read(&metadata_path).expect("metadata intact"),
            old_metadata
        );
        assert_eq!(fs::read(&glb_path).expect("glb intact"), old_glb);
        assert_eq!(
            fs::read(&preview_path).expect("preview intact"),
            old_preview
        );

        // A valid edited script regenerates and replaces metadata + artifacts.
        let changed = "units(\"mm\")\nblock = box(20, 30, 5)\n";
        tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), changed.into()),
        )
        .expect("changed script generates");
        let snapshot = state.snapshot_data().expect("snapshot after change");
        let new_view = snapshot.geometries[0].clone();
        assert_eq!(new_view.part_id, "part-0001");
        assert_eq!(new_view.triangles, 12);
        assert_eq!(new_view.vertices, 8);
        assert_eq!(new_view.faces, 6);
        assert_eq!(new_view.size, Some([20.0, 30.0, 5.0]));
        assert!((new_view.volume.expect("volume") - 3000.0).abs() < 0.001);
        assert_eq!(new_view.script_path, "parts/底盘/model.sculta");
        let new_metadata_bytes = fs::read(&metadata_path).expect("new metadata");
        assert_ne!(new_metadata_bytes, old_metadata);
        assert_ne!(fs::read(&glb_path).expect("new glb"), old_glb);
        let new_metadata: serde_json::Value =
            serde_json::from_slice(&new_metadata_bytes).expect("new metadata JSON");
        assert_eq!(new_metadata["triangles"], 12);
        assert_eq!(new_metadata["vertices"], 8);
        assert_eq!(new_metadata["faces"], 6);
        assert_eq!(new_metadata["size"], serde_json::json!([20.0, 30.0, 5.0]));
        assert_ne!(new_metadata["scriptHash"], serde_json::Value::Null);
        assert_eq!(
            fs::read_to_string(&script_path).expect("changed script saved"),
            changed.trim()
        );
        let read_back = state.read_part_glb("part-0001").expect("read new GLB");
        assert_eq!(read_back, fs::read(&glb_path).expect("new glb on disk"));

        // Missing binary: typed error with the checked path; the edited script
        // is still saved and the previous geometry view is untouched.
        let missing = dir.path.join("no-such-sculta.exe");
        state.set_sculta_binary_for_tests(&missing);
        let attempted = "units(\"mm\")\nblock = box(11, 11, 11)\n";
        let error = tauri::async_runtime::block_on(
            state.generate_part_geometry("part-0001".into(), attempted.into()),
        )
        .expect_err("missing binary is typed");
        assert_eq!(error.code, "sculta_not_available");
        assert!(!error.message.is_empty());
        assert!(
            error.message.contains("no-such-sculta.exe"),
            "message should list the checked binary: {}",
            error.message
        );
        assert_eq!(
            fs::read_to_string(&script_path).expect("attempted script saved"),
            attempted.trim()
        );
        assert_eq!(
            fs::read(&metadata_path).expect("metadata still previous"),
            new_metadata_bytes
        );
        let after_missing = state
            .snapshot_data()
            .expect("snapshot after missing binary");
        assert_eq!(after_missing.geometries, vec![new_view]);
    }
}
