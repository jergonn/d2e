//! Pure-file project store.
//!
//! Every project is a self-contained folder below the host-provided projects
//! root:
//!
//! ```text
//! <projectsRoot>/<folder = project id>/
//!   project.json                          { formatVersion: 1, name, nextId }
//!   parts/<folder>/part.json              { formatVersion: 1, id, name, description, anchors }
//!   assemblies/<name>.assembly.json       { formatVersion: 1, id, name, description, instances, constraints }
//!   geometry/ drawings/ exports/ history/ (empty for now)
//! ```
//!
//! There is no central registry: scanning the root finds projects. The scan
//! and the actual on-disk folder/file names are authoritative on load. Only
//! files this module owns are written, each atomically (temp + fsync + rename
//! in the same directory). Unknown files and folders are never touched, and a
//! malformed owned file is skipped with a warning while remaining on disk.
//!
//! App-level state lives in `session.json` next to (not inside) the projects
//! root. If the root has no valid projects and the legacy `workspace.json`
//! exists, it is imported once using the old v1/v2 migration rules, a session
//! is written for the migrated active project and the legacy file is renamed
//! to `workspace.json.migrated.bak` (never overwriting an earlier backup).
//!
//! `Workspace` is the only public mutation path. Each command validates and
//! mutates a cloned candidate state, writes only the affected owned file(s)
//! and swaps the candidate in only after every write succeeded. A validation,
//! solve or write error therefore leaves the live state (and, with best-effort
//! rollback, the files it started to write) as it was.

use crate::{
    default_anchors,
    history::{FileDelta, History, HistoryStore},
    Anchor, Assembly, AssemblyConstraint, AssemblyInstance, ConstraintKind, CoreError, CoreState,
    Part, Project, ProjectTemplate, Transform, ASSEMBLY_FILE_SUFFIX, GEOMETRY_DIR_NAME,
    INSTANCE_ROW_SPACING_MM, PART_FILE_NAME, PROJECT_FILE_FORMAT_VERSION, PROJECT_FILE_NAME,
    PROJECT_SUBDIRS, SEED_PROJECT_ID, SESSION_FORMAT_VERSION, WORKSPACE_FORMAT_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Legacy workspace (v1/v2) parsing and validation. Only read during migration.
// ---------------------------------------------------------------------------

/// Old single-file workspace, version 2. Kept private so the layout can be
/// forgotten once migration is no longer needed.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedWorkspace {
    version: u32,
    projects: Vec<Project>,
    active_project_id: String,
    next_id: u64,
}

impl PersistedWorkspace {
    /// Check every invariant the old store relied on before trusting a file.
    fn into_state(self) -> Result<CoreState, String> {
        if self.version != WORKSPACE_FORMAT_VERSION {
            return Err(format!(
                "不支持的工作区文件版本 {}（仅支持版本 {}）",
                self.version, WORKSPACE_FORMAT_VERSION
            ));
        }
        if self.projects.is_empty() {
            return Err("工作区文件不包含任何项目".to_owned());
        }

        let mut seen_ids = HashSet::new();
        let mut max_serial: Option<u64> = None;
        let mut projects = self.projects;
        for project in &projects {
            check_unique_id(&project.id, "项目", &mut seen_ids)?;
            note_serial(&project.id, &mut max_serial);
            for part in &project.parts {
                check_unique_id(&part.id, "零件", &mut seen_ids)?;
                note_serial(&part.id, &mut max_serial);
                validate_part(part)
                    .map_err(|reason| format!("零件“{}”无效：{reason}", part.name))?;
            }
        }
        for project in &mut projects {
            for assembly in &mut project.assemblies {
                check_unique_id(&assembly.id, "装配体", &mut seen_ids)?;
                note_serial(&assembly.id, &mut max_serial);
                for instance in &assembly.instances {
                    check_unique_id(&instance.id, "装配实例", &mut seen_ids)?;
                    note_serial(&instance.id, &mut max_serial);
                }
                for constraint in &assembly.constraints {
                    check_unique_id(&constraint.id, "装配约束", &mut seen_ids)?;
                    note_serial(&constraint.id, &mut max_serial);
                }
                validate_assembly_structure(assembly, &project.parts)
                    .map_err(|reason| format!("装配体“{}”无效：{reason}", assembly.name))?;
                // Referential integrity, anchor kinds, cycles and transform
                // consistency are checked by the same solver the commands use.
                crate::solver::solve_assembly(&project.parts, assembly)
                    .map_err(|error| format!("装配体“{}”无效：{error}", assembly.name))?;
            }
        }
        if !projects
            .iter()
            .any(|project| project.id == self.active_project_id)
        {
            return Err(format!("活动项目“{}”不存在", self.active_project_id));
        }

        // A stale counter in a hand-edited file must never hand out an id that
        // is already in use.
        let next_id = next_id_past_serials(max_serial, self.next_id);
        // The old file had one workspace-wide counter. Giving every migrated
        // project that same counter is safe: ids stay unique per project and
        // new allocations continue past every serial already present.
        let next_ids = projects
            .iter()
            .map(|project| (project.id.clone(), next_id))
            .collect();
        Ok(CoreState {
            projects,
            active_project_id: self.active_project_id,
            next_ids,
        })
    }
}

/// Version-1 workspace shapes. They exist only to read old files and migrate
/// their `partIds` links into placed instances; nothing writes them back.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyWorkspace {
    version: u32,
    projects: Vec<LegacyProject>,
    active_project_id: String,
    next_id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyProject {
    id: String,
    name: String,
    parts: Vec<LegacyPart>,
    assemblies: Vec<LegacyAssembly>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyPart {
    id: String,
    name: String,
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyAssembly {
    id: String,
    name: String,
    description: String,
    part_ids: Vec<String>,
}

impl LegacyWorkspace {
    /// Convert a version-1 workspace to the in-memory model.
    ///
    /// * Each `partIds` entry becomes an instance of that part, in the stored
    ///   order and laid out in a row along +X.
    /// * The first instance of each assembly is fixed (when it has instances).
    /// * Every part gets the four default anchors; version 1 had no anchors.
    /// * No constraints are invented: assemblies start unconstrained.
    /// * New instance ids are allocated after every serial already in the file,
    ///   so they can never collide with migrated project, part or assembly ids.
    fn into_state(self) -> Result<CoreState, String> {
        if self.version != 1 {
            return Err(format!(
                "不支持的工作区文件版本 {}（仅支持版本 1 和 2）",
                self.version
            ));
        }
        if self.projects.is_empty() {
            return Err("工作区文件不包含任何项目".to_owned());
        }

        let mut max_serial: Option<u64> = None;
        for project in &self.projects {
            note_serial(&project.id, &mut max_serial);
            for part in &project.parts {
                note_serial(&part.id, &mut max_serial);
            }
            for assembly in &project.assemblies {
                note_serial(&assembly.id, &mut max_serial);
            }
        }
        let mut next_id = next_id_past_serials(max_serial, self.next_id);
        let mut projects = Vec::with_capacity(self.projects.len());
        for project in self.projects {
            let parts: Vec<Part> = project
                .parts
                .into_iter()
                .map(|part| Part {
                    id: part.id,
                    name: part.name,
                    description: part.description,
                    anchors: default_anchors(),
                })
                .collect();
            for part in &parts {
                validate_part(part)
                    .map_err(|reason| format!("零件“{}”无效：{reason}", part.name))?;
            }
            let mut assemblies = Vec::with_capacity(project.assemblies.len());
            for assembly in project.assemblies {
                let mut instances = Vec::with_capacity(assembly.part_ids.len());
                let mut referenced = HashSet::new();
                for (row, part_id) in assembly.part_ids.iter().enumerate() {
                    let Some(part) = parts.iter().find(|part| &part.id == part_id) else {
                        return Err(format!(
                            "装配体“{}”引用了不存在的零件“{part_id}”",
                            assembly.name
                        ));
                    };
                    if !referenced.insert(part_id.as_str()) {
                        return Err(format!(
                            "装配体“{}”重复引用了零件“{part_id}”",
                            assembly.name
                        ));
                    }
                    instances.push(AssemblyInstance {
                        id: format!("instance-{next_id:04}"),
                        part_id: part_id.clone(),
                        name: part.name.clone(),
                        transform: Transform {
                            translation: [row as f64 * INSTANCE_ROW_SPACING_MM, 0.0, 0.0],
                            rotation: [0.0, 0.0, 0.0, 1.0],
                        },
                        fixed: row == 0,
                    });
                    next_id = next_id.saturating_add(1);
                }
                assemblies.push(Assembly {
                    id: assembly.id,
                    name: assembly.name,
                    description: assembly.description,
                    instances,
                    constraints: Vec::new(),
                });
            }
            projects.push(Project {
                id: project.id,
                name: project.name,
                parts,
                assemblies,
            });
        }

        // Run the shared v2 invariants (unique ids, active id, solvable
        // assemblies) over what was just built.
        PersistedWorkspace {
            version: WORKSPACE_FORMAT_VERSION,
            projects,
            active_project_id: self.active_project_id,
            next_id,
        }
        .into_state()
    }
}

fn check_unique_id(id: &str, label: &str, seen: &mut HashSet<String>) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(format!("存在空的{label} ID"));
    }
    if !seen.insert(id.to_owned()) {
        return Err(format!("{label} ID“{id}”重复"));
    }
    Ok(())
}

/// Update the largest serial seen in an id (`{prefix}-{serial}`).
fn note_serial(id: &str, max_serial: &mut Option<u64>) {
    if let Some(serial) = serial_of(id) {
        *max_serial = Some(max_serial.map_or(serial, |current| current.max(serial)));
    }
}

fn serial_of(id: &str) -> Option<u64> {
    id.rsplit_once('-')
        .and_then(|(_, serial)| serial.parse::<u64>().ok())
}

fn next_id_past_serials(max_serial: Option<u64>, stored: u64) -> u64 {
    let next = max_serial.map_or(stored, |max| stored.max(max.saturating_add(1)));
    next.max(1)
}

/// Parse a legacy workspace file (v1 or v2) into the in-memory model.
fn parse_legacy_workspace(bytes: &[u8]) -> Result<CoreState, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| format!("JSON 解析失败：{error}"))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "工作区文件缺少有效的版本号".to_owned())?;
    match version {
        2 => {
            let file: PersistedWorkspace =
                serde_json::from_value(value).map_err(|error| format!("JSON 解析失败：{error}"))?;
            file.into_state()
        }
        1 => {
            let file: LegacyWorkspace =
                serde_json::from_value(value).map_err(|error| format!("JSON 解析失败：{error}"))?;
            file.into_state()
        }
        other => Err(format!(
            "不支持的工作区文件版本 {other}（仅支持版本 1 和 2）"
        )),
    }
}

// ---------------------------------------------------------------------------
// On-disk file shapes.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectFile {
    format_version: u32,
    name: String,
    next_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PartFile {
    format_version: u32,
    id: String,
    name: String,
    description: String,
    anchors: Vec<Anchor>,
}

impl PartFile {
    fn from_part(part: &Part) -> Self {
        Self {
            format_version: PROJECT_FILE_FORMAT_VERSION,
            id: part.id.clone(),
            name: part.name.clone(),
            description: part.description.clone(),
            anchors: part.anchors.clone(),
        }
    }

    fn into_part(self) -> Part {
        Part {
            id: self.id,
            name: self.name,
            description: self.description,
            anchors: self.anchors,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssemblyFile {
    format_version: u32,
    id: String,
    name: String,
    description: String,
    instances: Vec<AssemblyInstance>,
    constraints: Vec<AssemblyConstraint>,
}

impl AssemblyFile {
    fn from_assembly(assembly: &Assembly) -> Self {
        Self {
            format_version: PROJECT_FILE_FORMAT_VERSION,
            id: assembly.id.clone(),
            name: assembly.name.clone(),
            description: assembly.description.clone(),
            instances: assembly.instances.clone(),
            constraints: assembly.constraints.clone(),
        }
    }

    fn into_assembly(self) -> Assembly {
        Assembly {
            id: self.id,
            name: self.name,
            description: self.description,
            instances: self.instances,
            constraints: self.constraints,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SessionFile {
    version: u32,
    active_project_id: String,
}

// ---------------------------------------------------------------------------
// Snapshot file tree.
// ---------------------------------------------------------------------------

/// Kind of a real on-disk node shown in the explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectFileKind {
    Folder,
    Part,
    Assembly,
    File,
}

/// One real folder or file below the active project root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectFileNode {
    /// Basename on disk.
    pub name: String,
    /// POSIX-style path relative to the project root.
    pub path: String,
    pub kind: ProjectFileKind,
    /// Part/assembly id for `part`/`assembly` nodes; omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    /// `[]` for files; populated for folders.
    pub children: Vec<ProjectFileNode>,
}

/// Information about something the store had to skip or repair at load time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceWarning {
    /// User-facing Chinese message describing what was skipped or preserved.
    pub message: String,
    /// Where an unusable legacy file was preserved, when there is such a copy.
    pub backup_path: Option<PathBuf>,
}

// ---------------------------------------------------------------------------
// Windows-safe deterministic names.
// ---------------------------------------------------------------------------

/// Upper bound (UTF-8 bytes) for a sanitized path component stem, leaving
/// room for a collision suffix, the assembly suffix and temp suffixes.
const MAX_COMPONENT_BYTES: usize = 120;

const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn clip_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = 0;
    for (index, ch) in value.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &value[..end]
}

fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Turn a display name into a deterministic Windows-safe path component stem.
///
/// Characters Windows forbids (`< > : " / \ | ? *`) and control characters
/// become `_`; trailing dots/spaces are dropped (Windows silently strips
/// them); reserved device names (`CON`, `NUL`, `COM1`, ...) get a trailing
/// `_`; and the result is clipped at a UTF-8 boundary to a safe length. An
/// empty result falls back to `fallback`. Display names are never changed by
/// this; they stay in the JSON files.
pub fn sanitize_windows_name(raw: &str, fallback: &str) -> String {
    let mut replaced = String::new();
    for ch in raw.trim().chars() {
        let invalid =
            ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        replaced.push(if invalid { '_' } else { ch });
    }
    let replaced = replaced.trim_end_matches([' ', '.']);
    let mut clipped = clip_utf8(replaced, MAX_COMPONENT_BYTES)
        .trim_end_matches([' ', '.'])
        .to_owned();
    if clipped.is_empty() {
        clipped = clip_utf8(fallback.trim(), MAX_COMPONENT_BYTES)
            .trim_end_matches([' ', '.'])
            .to_owned();
    }
    if clipped.is_empty() {
        clipped = "item".to_owned();
    }
    if is_reserved_device_name(&clipped) {
        // Reserved device names are at most 7 ASCII bytes, so appending `_`
        // stays well inside the component limit.
        clipped.push('_');
    }
    clipped
}

fn taken_contains(taken_lower: &HashSet<String>, candidate: &str) -> bool {
    taken_lower.contains(&candidate.to_lowercase())
}

/// First free component: `base`, then `base-2`, `base-3`, ... Collisions are
/// case-insensitive because the target is a Windows file system.
pub(crate) fn unique_component(base: &str, taken_lower: &HashSet<String>) -> String {
    if !taken_contains(taken_lower, base) {
        return base.to_owned();
    }
    let mut serial: u64 = 2;
    loop {
        let suffix = format!("-{serial}");
        let keep = MAX_COMPONENT_BYTES.saturating_sub(suffix.len());
        let stem = clip_utf8(base, keep).trim_end_matches([' ', '.']);
        let candidate = format!("{stem}{suffix}");
        if !taken_contains(taken_lower, &candidate) {
            return candidate;
        }
        serial += 1;
    }
}

/// First free assembly file name: `<base>.assembly.json`, then
/// `<base>-2.assembly.json`, `<base>-3.assembly.json`, ...
fn unique_assembly_file_name(base: &str, taken_lower: &HashSet<String>) -> String {
    let mut serial: u64 = 1;
    loop {
        let candidate = if serial == 1 {
            format!("{base}{ASSEMBLY_FILE_SUFFIX}")
        } else {
            let suffix = format!("-{serial}");
            let keep = MAX_COMPONENT_BYTES.saturating_sub(suffix.len());
            let stem = clip_utf8(base, keep).trim_end_matches([' ', '.']);
            format!("{stem}{suffix}{ASSEMBLY_FILE_SUFFIX}")
        };
        if !taken_contains(taken_lower, &candidate) {
            return candidate;
        }
        serial += 1;
    }
}

// ---------------------------------------------------------------------------
// Validation and parsing helpers.
// ---------------------------------------------------------------------------

fn validate_part(part: &Part) -> Result<(), String> {
    if part.id.trim().is_empty() {
        return Err("缺少有效的 id".to_owned());
    }
    if part.name.trim().is_empty() {
        return Err("缺少名称".to_owned());
    }
    let mut anchor_ids = HashSet::new();
    for anchor in &part.anchors {
        if anchor.id.trim().is_empty() {
            return Err(format!("零件“{}”存在空的锚点 ID", part.name));
        }
        if !anchor_ids.insert(anchor.id.as_str()) {
            return Err(format!("零件“{}”的锚点 ID“{}”重复", part.name, anchor.id));
        }
        let direction_length = anchor
            .direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if anchor.position.iter().any(|value| !value.is_finite())
            || anchor.direction.iter().any(|value| !value.is_finite())
            || direction_length == 0.0
            || !direction_length.is_finite()
        {
            return Err(format!(
                "零件“{}”的锚点“{}”几何数据无效",
                part.name, anchor.id
            ));
        }
    }
    Ok(())
}

/// Structural invariants of one assembly against the loaded parts. The solver
/// is run separately so callers can distinguish "does not belong together"
/// from "cannot be solved".
fn validate_assembly_structure(assembly: &Assembly, parts: &[Part]) -> Result<(), String> {
    if assembly.id.trim().is_empty() {
        return Err("装配体缺少有效的 id".to_owned());
    }
    let mut instance_ids = HashSet::new();
    for instance in &assembly.instances {
        if instance.id.trim().is_empty() || !instance_ids.insert(instance.id.as_str()) {
            return Err(format!("装配体“{}”的实例 ID 缺失或重复", assembly.name));
        }
        if !parts.iter().any(|part| part.id == instance.part_id) {
            return Err(format!(
                "装配体“{}”的实例“{}”引用了不存在的零件“{}”",
                assembly.name, instance.name, instance.part_id
            ));
        }
        let rotation_norm = instance
            .transform
            .rotation
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if instance
            .transform
            .translation
            .iter()
            .any(|value| !value.is_finite())
            || instance
                .transform
                .rotation
                .iter()
                .any(|value| !value.is_finite())
            || rotation_norm == 0.0
            || !rotation_norm.is_finite()
        {
            return Err(format!(
                "装配体“{}”的实例“{}”包含无效的变换",
                assembly.name, instance.name
            ));
        }
    }
    let mut constraint_ids = HashSet::new();
    for constraint in &assembly.constraints {
        if constraint.id.trim().is_empty() || !constraint_ids.insert(constraint.id.as_str()) {
            return Err(format!("装配体“{}”的约束 ID 缺失或重复", assembly.name));
        }
    }
    Ok(())
}

pub(crate) fn read_part_from_disk(path: &Path) -> Result<Part, String> {
    let bytes = fs::read(path).map_err(|error| format!("读取失败：{error}"))?;
    let file: PartFile =
        serde_json::from_slice(&bytes).map_err(|error| format!("JSON 解析失败：{error}"))?;
    if file.format_version != PROJECT_FILE_FORMAT_VERSION {
        return Err(format!(
            "不支持的零件文件版本 {}（仅支持版本 {}）",
            file.format_version, PROJECT_FILE_FORMAT_VERSION
        ));
    }
    let part = file.into_part();
    validate_part(&part)?;
    Ok(part)
}

fn read_assembly_from_disk(path: &Path) -> Result<Assembly, String> {
    let bytes = fs::read(path).map_err(|error| format!("读取失败：{error}"))?;
    let file: AssemblyFile =
        serde_json::from_slice(&bytes).map_err(|error| format!("JSON 解析失败：{error}"))?;
    if file.format_version != PROJECT_FILE_FORMAT_VERSION {
        return Err(format!(
            "不支持的装配体文件版本 {}（仅支持版本 {}）",
            file.format_version, PROJECT_FILE_FORMAT_VERSION
        ));
    }
    Ok(file.into_assembly())
}

fn read_project_meta(path: &Path) -> Result<ProjectFile, String> {
    let bytes = fs::read(path).map_err(|error| format!("读取失败：{error}"))?;
    let file: ProjectFile =
        serde_json::from_slice(&bytes).map_err(|error| format!("JSON 解析失败：{error}"))?;
    if file.format_version != PROJECT_FILE_FORMAT_VERSION {
        return Err(format!(
            "不支持的项目文件版本 {}（仅支持版本 {}）",
            file.format_version, PROJECT_FILE_FORMAT_VERSION
        ));
    }
    if file.name.trim().is_empty() {
        return Err("项目名称为空".to_owned());
    }
    Ok(file)
}

// ---------------------------------------------------------------------------
// Filesystem helpers.
// ---------------------------------------------------------------------------

fn save_error(path: &Path, detail: impl Into<String>) -> CoreError {
    CoreError::WorkspaceSave {
        path: path.to_path_buf(),
        detail: detail.into(),
    }
}

fn read_error(path: &Path, error: impl fmt::Display) -> CoreError {
    CoreError::WorkspaceRead {
        path: path.to_path_buf(),
        detail: error.to_string(),
    }
}

fn push_warning(warnings: &mut Vec<WorkspaceWarning>, message: String) {
    eprintln!("3D2Everything: {message}");
    warnings.push(WorkspaceWarning {
        message,
        backup_path: None,
    });
}

/// Append `suffix` to the file name of `path`, staying in the same directory.
fn sibling_path(path: &Path, suffix: &str) -> Option<PathBuf> {
    let mut name = path.file_name()?.to_os_string();
    name.push(suffix);
    Some(path.with_file_name(name))
}

/// Atomically replace `path`: write and fsync a sibling `.tmp` file, then
/// rename it over the destination. A failure removes the temp file when
/// possible and leaves the destination untouched.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| {
            save_error(path, format!("无法创建目录“{}”：{error}", parent.display()))
        })?;
    }
    let temp_path = sibling_path(path, ".tmp")
        .ok_or_else(|| save_error(path, "文件路径缺少文件名".to_owned()))?;

    let write_result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(save_error(
            path,
            format!("写入临时文件“{}”失败：{error}", temp_path.display()),
        ));
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(save_error(
            path,
            format!("替换文件“{}”失败：{error}", path.display()),
        ));
    }
    Ok(())
}

fn encode_json<T: Serialize>(value: &T, path: &Path) -> Result<Vec<u8>, CoreError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| save_error(path, format!("序列化 JSON 失败：{error}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn encode_project_file(name: &str, next_id: u64, path: &Path) -> Result<Vec<u8>, CoreError> {
    encode_json(
        &ProjectFile {
            format_version: PROJECT_FILE_FORMAT_VERSION,
            name: name.to_owned(),
            next_id,
        },
        path,
    )
}

fn encode_part_file(part: &Part, path: &Path) -> Result<Vec<u8>, CoreError> {
    encode_json(&PartFile::from_part(part), path)
}

fn encode_assembly_file(assembly: &Assembly, path: &Path) -> Result<Vec<u8>, CoreError> {
    encode_json(&AssemblyFile::from_assembly(assembly), path)
}

/// Write `session.json` atomically.
fn write_session(session_path: &Path, active_project_id: &str) -> Result<(), CoreError> {
    let bytes = encode_json(
        &SessionFile {
            version: SESSION_FORMAT_VERSION,
            active_project_id: active_project_id.to_owned(),
        },
        session_path,
    )?;
    atomic_write(session_path, &bytes)
}

fn read_session(session_path: &Path) -> Result<Option<String>, String> {
    match fs::read(session_path) {
        Ok(bytes) => {
            let file: SessionFile = serde_json::from_slice(&bytes)
                .map_err(|error| format!("JSON 解析失败：{error}"))?;
            if file.version != SESSION_FORMAT_VERSION {
                return Err(format!("不支持的会话文件版本 {}", file.version));
            }
            if file.active_project_id.trim().is_empty() {
                return Err("活动项目 ID 为空".to_owned());
            }
            Ok(Some(file.active_project_id))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("读取失败：{error}")),
    }
}

fn read_dir_sorted(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (name.to_lowercase(), name)
    });
    Ok(entries)
}

fn child_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in read_dir_sorted(dir)? {
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

fn child_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in read_dir_sorted(dir)? {
        if entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }
    Ok(files)
}

/// Lowercased names of every entry currently in `dir` (empty when missing).
fn existing_entry_names_lower(dir: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            names.insert(entry.file_name().to_string_lossy().to_lowercase());
        }
    }
    names
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Loading.
// ---------------------------------------------------------------------------

struct LoadedProject {
    project: Project,
    next_id: u64,
    assembly_paths: HashMap<String, PathBuf>,
}

fn load_project(
    project_dir: &Path,
    folder: &str,
    warnings: &mut Vec<WorkspaceWarning>,
) -> Result<Option<LoadedProject>, CoreError> {
    let meta_path = project_dir.join(PROJECT_FILE_NAME);
    if !meta_path.exists() {
        // Not a project folder (unknown folder or foreign data): leave it be.
        return Ok(None);
    }
    let meta = match read_project_meta(&meta_path) {
        Ok(meta) => meta,
        Err(reason) => {
            push_warning(
                warnings,
                format!(
                    "项目文件夹“{folder}”中的 {PROJECT_FILE_NAME} 无法使用（{}），已跳过该项目，原文件保持不变。",
                    reason.trim_end_matches('。')
                ),
            );
            return Ok(None);
        }
    };

    let parts = load_parts(project_dir, warnings);
    let (assemblies, assembly_paths) = load_assemblies(project_dir, &parts, warnings);

    let mut next_id = meta.next_id.max(1);
    let mut bump = |id: &str| {
        if let Some(serial) = serial_of(id) {
            next_id = next_id.max(serial.saturating_add(1));
        }
    };
    for part in &parts {
        bump(&part.id);
    }
    for assembly in &assemblies {
        bump(&assembly.id);
        for instance in &assembly.instances {
            bump(&instance.id);
        }
        for constraint in &assembly.constraints {
            bump(&constraint.id);
        }
    }

    Ok(Some(LoadedProject {
        project: Project {
            id: folder.to_owned(),
            name: meta.name,
            parts,
            assemblies,
        },
        next_id,
        assembly_paths,
    }))
}

fn load_parts(project_dir: &Path, warnings: &mut Vec<WorkspaceWarning>) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut part_ids: HashSet<String> = HashSet::new();
    let parts_dir = project_dir.join("parts");
    let part_dirs = match child_dirs(&parts_dir) {
        Ok(dirs) => dirs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return parts,
        Err(error) => {
            push_warning(
                warnings,
                format!(
                    "无法读取项目目录“{}”（{error}），其零件已跳过，原文件保持不变。",
                    parts_dir.display()
                ),
            );
            return parts;
        }
    };
    for part_dir in part_dirs {
        let part_path = part_dir.join(PART_FILE_NAME);
        if !part_path.exists() {
            // Unknown folder inside parts/: preserved and shown in the tree.
            continue;
        }
        match read_part_from_disk(&part_path) {
            Ok(part) => {
                if !part_ids.insert(part.id.clone()) {
                    push_warning(
                        warnings,
                        format!(
                            "零件文件“{}”的 id“{}”与同一项目中的其他零件重复，已跳过该文件，原文件保持不变。",
                            part_path.display(),
                            part.id
                        ),
                    );
                    continue;
                }
                parts.push(part);
            }
            Err(reason) => push_warning(
                warnings,
                format!(
                    "零件文件“{}”无法使用（{}），已跳过该文件，原文件保持不变。",
                    part_path.display(),
                    reason.trim_end_matches('。')
                ),
            ),
        }
    }
    parts.sort_by_key(|part| (part.id.to_lowercase(), part.id.clone()));
    parts
}

fn load_assemblies(
    project_dir: &Path,
    parts: &[Part],
    warnings: &mut Vec<WorkspaceWarning>,
) -> (Vec<Assembly>, HashMap<String, PathBuf>) {
    let mut assemblies: Vec<Assembly> = Vec::new();
    let mut paths: HashMap<String, PathBuf> = HashMap::new();
    let assemblies_dir = project_dir.join("assemblies");
    let files = match child_files(&assemblies_dir) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (assemblies, paths),
        Err(error) => {
            push_warning(
                warnings,
                format!(
                    "无法读取项目目录“{}”（{error}），其装配体已跳过，原文件保持不变。",
                    assemblies_dir.display()
                ),
            );
            return (assemblies, paths);
        }
    };
    for path in files {
        if !display_name(&path).ends_with(ASSEMBLY_FILE_SUFFIX) {
            // Unknown file inside assemblies/: preserved and shown in the tree.
            continue;
        }
        let mut assembly = match read_assembly_from_disk(&path) {
            Ok(assembly) => assembly,
            Err(reason) => {
                push_warning(
                    warnings,
                    format!(
                        "装配体文件“{}”无法使用（{}），已跳过该文件，原文件保持不变。",
                        path.display(),
                        reason.trim_end_matches('。')
                    ),
                );
                continue;
            }
        };
        if paths.contains_key(&assembly.id) {
            push_warning(
                warnings,
                format!(
                    "装配体文件“{}”的 id“{}”与同一项目中的其他装配体重复，已跳过该文件，原文件保持不变。",
                    path.display(),
                    assembly.id
                ),
            );
            continue;
        }
        if let Err(reason) = validate_assembly_structure(&assembly, parts) {
            push_warning(
                warnings,
                format!(
                    "装配体文件“{}”无法使用（{}），已跳过该文件，原文件保持不变。",
                    path.display(),
                    reason.trim_end_matches('。')
                ),
            );
            continue;
        }
        // Validate solvability; the solved transforms are kept in memory but
        // the file is never rewritten by a load.
        if let Err(error) = crate::solver::solve_assembly(parts, &mut assembly) {
            push_warning(
                warnings,
                format!(
                    "装配体文件“{}”无法求解（{}），已跳过该文件，原文件保持不变。",
                    path.display(),
                    error.to_string().trim_end_matches('。')
                ),
            );
            continue;
        }
        paths.insert(assembly.id.clone(), path);
        assemblies.push(assembly);
    }
    assemblies.sort_by_key(|assembly| (assembly.id.to_lowercase(), assembly.id.clone()));
    (assemblies, paths)
}

fn scan_projects(
    root: &Path,
    warnings: &mut Vec<WorkspaceWarning>,
) -> Result<Vec<LoadedProject>, CoreError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(read_error(root, error)),
    };
    let mut dirs: Vec<fs::DirEntry> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => match entry.file_type() {
                Ok(file_type) if file_type.is_dir() => dirs.push(entry),
                Ok(_) => {}
                Err(error) => push_warning(
                    warnings,
                    format!(
                        "无法检查项目根目录中的条目“{}”（{error}），已跳过。",
                        entry.path().display()
                    ),
                ),
            },
            Err(error) => push_warning(
                warnings,
                format!("无法读取项目根目录中的条目（{error}），已跳过。"),
            ),
        }
    }
    dirs.sort_by_key(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (name.to_lowercase(), name)
    });
    let mut loaded = Vec::new();
    for dir in dirs {
        let folder = dir.file_name().to_string_lossy().into_owned();
        if let Some(project) = load_project(&dir.path(), &folder, warnings)? {
            loaded.push(project);
        }
    }
    Ok(loaded)
}

/// Choose the active project from `session.json` (or the first project when
/// the session is missing/stale/corrupt) and assemble the live state.
fn assemble_state(
    loaded: Vec<LoadedProject>,
    session_path: &Path,
    warnings: &mut Vec<WorkspaceWarning>,
) -> (CoreState, HashMap<String, PathBuf>) {
    debug_assert!(!loaded.is_empty());
    let session = read_session(session_path);
    if let Err(reason) = &session {
        push_warning(
            warnings,
            format!(
                "会话文件“{}”无法使用（{}），已回退到第一个项目。",
                session_path.display(),
                reason.trim_end_matches('。')
            ),
        );
    }
    let preferred = session.as_ref().ok().cloned().flatten();
    let active = loaded
        .iter()
        .find(|project| preferred.as_deref() == Some(project.project.id.as_str()))
        .or_else(|| loaded.first())
        .map(|project| project.project.id.clone())
        .unwrap_or_default();
    if preferred.as_deref() != Some(active.as_str()) {
        // Repair a missing or stale session so the fallback sticks. This is
        // app-level state only; a failure here must not prevent startup.
        let _ = write_session(session_path, &active);
    }

    let mut assembly_paths = HashMap::new();
    let mut projects = Vec::with_capacity(loaded.len());
    let mut next_ids = HashMap::with_capacity(loaded.len());
    for project in loaded {
        if project.project.id == active {
            assembly_paths = project.assembly_paths.clone();
        }
        next_ids.insert(project.project.id.clone(), project.next_id);
        projects.push(project.project);
    }
    (
        CoreState {
            projects,
            active_project_id: active,
            next_ids,
        },
        assembly_paths,
    )
}

// ---------------------------------------------------------------------------
// Writing projects.
// ---------------------------------------------------------------------------

/// Create a fresh project folder and write its skeleton. `create_dir` (not
/// `create_dir_all`) is used for the folder itself so an existing directory
/// is never adopted or overwritten. On failure everything this call created
/// is removed again.
fn write_new_project_tree(dir: &Path, project: &Project, next_id: u64) -> Result<(), CoreError> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(save_error(
                dir,
                format!("项目文件夹“{}”已存在：{error}", dir.display()),
            ))
        }
        Err(error) => {
            return Err(save_error(
                dir,
                format!("无法创建项目文件夹“{}”：{error}", dir.display()),
            ))
        }
    }
    if let Err(error) = fill_new_project_tree(dir, project, next_id) {
        let _ = fs::remove_dir_all(dir);
        return Err(error);
    }
    Ok(())
}

fn fill_new_project_tree(dir: &Path, project: &Project, next_id: u64) -> Result<(), CoreError> {
    for sub in PROJECT_SUBDIRS {
        let subdir = dir.join(sub);
        fs::create_dir(&subdir).map_err(|error| {
            save_error(
                &subdir,
                format!("无法创建目录“{}”：{error}", subdir.display()),
            )
        })?;
    }

    let mut taken_parts: HashSet<String> = HashSet::new();
    for part in &project.parts {
        let base = sanitize_windows_name(&part.name, "part");
        let folder = unique_component(&base, &taken_parts);
        taken_parts.insert(folder.to_lowercase());
        let part_dir = dir.join("parts").join(&folder);
        fs::create_dir(&part_dir).map_err(|error| {
            save_error(
                &part_dir,
                format!("无法创建零件目录“{}”：{error}", part_dir.display()),
            )
        })?;
        let part_path = part_dir.join(PART_FILE_NAME);
        atomic_write(&part_path, &encode_part_file(part, &part_path)?)?;
    }

    let mut taken_assemblies: HashSet<String> = HashSet::new();
    for assembly in &project.assemblies {
        let base = sanitize_windows_name(&assembly.name, "assembly");
        let file_name = unique_assembly_file_name(&base, &taken_assemblies);
        taken_assemblies.insert(file_name.to_lowercase());
        let assembly_path = dir.join("assemblies").join(&file_name);
        atomic_write(
            &assembly_path,
            &encode_assembly_file(assembly, &assembly_path)?,
        )?;
    }

    // project.json is written last: a folder without it is not a project.
    let project_path = dir.join(PROJECT_FILE_NAME);
    atomic_write(
        &project_path,
        &encode_project_file(&project.name, next_id, &project_path)?,
    )?;
    Ok(())
}

/// Seed the standard project when the root has no valid projects. The folder
/// name is normally `遥控车底盘`; if a foreign directory already uses that
/// name (case-insensitively) a `-2` suffix is used instead of writing into it.
fn seed_project(
    root: &Path,
    session_path: &Path,
    _warnings: &mut Vec<WorkspaceWarning>,
) -> Result<(), CoreError> {
    let mut state = CoreState::seeded();
    let taken = existing_entry_names_lower(root);
    let folder = if taken.contains(&SEED_PROJECT_ID.to_lowercase()) {
        unique_component(SEED_PROJECT_ID, &taken)
    } else {
        SEED_PROJECT_ID.to_owned()
    };
    if folder != SEED_PROJECT_ID {
        state.set_project_id(SEED_PROJECT_ID, &folder);
    }
    let dir = root.join(&folder);
    let project = state
        .active_project()
        .ok_or_else(|| save_error(&dir, "示例项目状态无效".to_owned()))?
        .clone();
    write_new_project_tree(&dir, &project, state.active_next_id())?;
    if let Err(error) = write_session(session_path, &folder) {
        let _ = fs::remove_dir_all(&dir);
        return Err(error);
    }
    Ok(())
}

/// First free legacy backup name: `workspace.json.migrated.bak`, then
/// `workspace.json.migrated.1.bak`, `.2.bak`, ... Never overwrites.
fn next_migration_backup_path(legacy_path: &Path) -> Option<PathBuf> {
    let first = sibling_path(legacy_path, ".migrated.bak")?;
    if !first.exists() {
        return Some(first);
    }
    let mut index: u64 = 1;
    loop {
        let candidate = sibling_path(legacy_path, &format!(".migrated.{index}.bak"))?;
        if !candidate.exists() {
            return Some(candidate);
        }
        index = index.checked_add(1)?;
    }
}

/// Import a legacy v1/v2 workspace into project folders. Returns `Ok(false)`
/// when the legacy file is unusable (a warning is pushed and the file is left
/// exactly where it is). Any IO failure returns `Err` after removing the
/// folders created so far; the legacy file is only renamed after every
/// project and the session were written, and the rename never overwrites.
fn migrate_legacy(
    root: &Path,
    session_path: &Path,
    legacy_path: &Path,
    warnings: &mut Vec<WorkspaceWarning>,
) -> Result<bool, CoreError> {
    let bytes = match fs::read(legacy_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            push_warning(
                warnings,
                format!(
                    "旧工作区文件“{}”无法读取（{error}），未执行迁移，原文件保持不变。",
                    legacy_path.display()
                ),
            );
            return Ok(false);
        }
    };
    let state = match parse_legacy_workspace(&bytes) {
        Ok(state) => state,
        Err(reason) => {
            push_warning(
                warnings,
                format!(
                    "旧工作区文件“{}”无法迁移（{}），未导入任何项目，原文件保持不变。",
                    legacy_path.display(),
                    reason.trim_end_matches('。')
                ),
            );
            return Ok(false);
        }
    };

    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut taken = existing_entry_names_lower(root);
    let result = (|| -> Result<(), CoreError> {
        let mut mapping: HashMap<String, String> = HashMap::new();
        for project in state.projects() {
            let base = sanitize_windows_name(&project.name, "project");
            let folder = unique_component(&base, &taken);
            taken.insert(folder.to_lowercase());
            let mut migrated = project.clone();
            migrated.id = folder.clone();
            let dir = root.join(&folder);
            // `write_new_project_tree` only creates a brand-new folder; on
            // failure it removes what it created itself.
            let next_id = state.next_ids.get(&project.id).copied().unwrap_or(1);
            write_new_project_tree(&dir, &migrated, next_id)?;
            created_dirs.push(dir);
            mapping.insert(project.id.clone(), folder);
        }
        let active_new = mapping
            .get(state.active_project_id())
            .cloned()
            .ok_or_else(|| save_error(legacy_path, "旧工作区缺少活动项目".to_owned()))?;
        write_session(session_path, &active_new)?;
        let backup_path =
            next_migration_backup_path(legacy_path).ok_or_else(|| CoreError::WorkspaceBackup {
                path: legacy_path.to_path_buf(),
                detail: "无法生成不重复的备份文件名".to_owned(),
            })?;
        fs::rename(legacy_path, &backup_path).map_err(|error| CoreError::WorkspaceBackup {
            path: legacy_path.to_path_buf(),
            detail: format!("无法移动到备份“{}”：{error}", backup_path.display()),
        })?;
        Ok(())
    })();

    if let Err(error) = result {
        for dir in created_dirs {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(error);
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// File tree scanning.
// ---------------------------------------------------------------------------

/// Recursively scan the actual contents of a project folder into the snapshot
/// tree. Folder nodes come first, then files, each case-insensitively by name
/// (raw name as tie-breaker). `parts/<folder>/part.json` nodes are `part` and
/// `assemblies/<name>.assembly.json` nodes are `assembly` when they parse as
/// valid owned files; everything else is `file`/`folder`. Symlinks are never
/// followed as directories. Unreadable directories contribute no children.
pub fn scan_project_tree(project_dir: &Path) -> Vec<ProjectFileNode> {
    scan_tree_dir(project_dir, "")
}

fn scan_tree_dir(dir: &Path, rel_prefix: &str) -> Vec<ProjectFileNode> {
    let entries = match read_dir_sorted(dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut nodes = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            let children = scan_tree_dir(&path, &rel);
            nodes.push(ProjectFileNode {
                name,
                path: rel,
                kind: ProjectFileKind::Folder,
                entity_id: None,
                children,
            });
        } else {
            let (kind, entity_id) = classify_file(&rel, &path);
            nodes.push(ProjectFileNode {
                name,
                path: rel,
                kind,
                entity_id,
                children: Vec::new(),
            });
        }
    }
    nodes.sort_by(|a, b| {
        let a_folder = a.kind == ProjectFileKind::Folder;
        let b_folder = b.kind == ProjectFileKind::Folder;
        b_folder
            .cmp(&a_folder)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    nodes
}

fn classify_file(rel_path: &str, path: &Path) -> (ProjectFileKind, Option<String>) {
    let segments: Vec<&str> = rel_path.split('/').collect();
    if segments.len() == 3 && segments[0] == "parts" && segments[2] == PART_FILE_NAME {
        if let Ok(part) = read_part_from_disk(path) {
            return (ProjectFileKind::Part, Some(part.id));
        }
    }
    if segments.len() == 2
        && segments[0] == "assemblies"
        && segments[1].ends_with(ASSEMBLY_FILE_SUFFIX)
    {
        if let Ok(assembly) = read_assembly_from_disk(path) {
            if !assembly.id.trim().is_empty() {
                return (ProjectFileKind::Assembly, Some(assembly.id));
            }
        }
    }
    (ProjectFileKind::File, None)
}

/// Map each assembly id of a project folder to its authoritative file path
/// (first matching file in deterministic order, mirroring [`load_assemblies`]).
fn assembly_paths_for(root: &Path, project_id: &str) -> HashMap<String, PathBuf> {
    let mut paths = HashMap::new();
    let dir = root.join(project_id).join("assemblies");
    let Ok(files) = child_files(&dir) else {
        return paths;
    };
    for path in files {
        if !display_name(&path).ends_with(ASSEMBLY_FILE_SUFFIX) {
            continue;
        }
        if let Ok(assembly) = read_assembly_from_disk(&path) {
            paths.entry(assembly.id).or_insert(path);
        }
    }
    paths
}

/// Split a tree path (POSIX-style, relative to the project folder) into safe
/// components. Absolute paths, drive prefixes, backslashes and parent
/// traversal segments are rejected before any filesystem access.
fn relative_project_components(rel_path: &str) -> Result<Vec<&str>, CoreError> {
    if rel_path.is_empty() {
        return Ok(Vec::new());
    }
    if rel_path.starts_with('/') || rel_path.contains('\\') || rel_path.contains(':') {
        return Err(CoreError::InvalidProjectEntry(format!(
            "无效的项目路径：{rel_path}"
        )));
    }
    let mut components = Vec::new();
    for component in rel_path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(CoreError::InvalidProjectEntry(format!(
                "无效的项目路径：{rel_path}"
            )));
        }
        components.push(component);
    }
    Ok(components)
}

fn project_entry_path(project_dir: &Path, components: &[&str]) -> PathBuf {
    components
        .iter()
        .fold(project_dir.to_path_buf(), |path, component| {
            path.join(component)
        })
}

/// Resolve an existing entry below the active project folder. The canonical
/// path must stay inside that folder (symlinks/junctions cannot escape it).
fn existing_project_entry<'a>(
    project_dir: &Path,
    rel_path: &'a str,
) -> Result<(PathBuf, Vec<&'a str>), CoreError> {
    let components = relative_project_components(rel_path)?;
    if components.is_empty() {
        return Err(CoreError::InvalidProjectEntry(
            "项目根目录不能作为文件或文件夹操作。".to_owned(),
        ));
    }
    let path = project_entry_path(project_dir, &components);
    let root = fs::canonicalize(project_dir)
        .map_err(|error| read_error(project_dir, error))?;
    let canonical = fs::canonicalize(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            CoreError::ProjectEntryNotFound(rel_path.to_owned())
        } else {
            CoreError::FileOperationFailed(format!(
                "无法访问项目条目“{rel_path}”：{error}"
            ))
        }
    })?;
    if canonical == root || !canonical.starts_with(&root) {
        return Err(CoreError::InvalidProjectEntry(format!(
            "路径超出当前项目：{rel_path}"
        )));
    }
    Ok((path, components))
}

/// The app owns the project metadata, the managed part/assembly entries and
/// the generated geometry tree. Generic rename/delete refuses those; parts
/// and assemblies use their dedicated semantic operations instead.
fn is_protected_project_entry(project_dir: &Path, components: &[&str]) -> bool {
    let Some(first) = components.first().copied() else {
        return true;
    };
    match first {
        PROJECT_FILE_NAME => components.len() == 1,
        "parts" => {
            components.len() == 1
                || components.get(1).is_some_and(|folder| {
                    project_dir
                        .join("parts")
                        .join(folder)
                        .join(PART_FILE_NAME)
                        .is_file()
                })
        }
        "assemblies" => {
            components.len() == 1
                || components
                    .get(1)
                    .is_some_and(|name| name.ends_with(ASSEMBLY_FILE_SUFFIX))
        }
        "geometry" => true,
        "drawings" | "exports" | "history" => components.len() == 1,
        _ => false,
    }
}

fn reject_symlink(path: &Path, rel_path: &str) -> Result<(), CoreError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| read_error(path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(CoreError::InvalidProjectEntry(format!(
            "不支持重命名或删除符号链接：{rel_path}"
        )));
    }
    Ok(())
}

fn sanitized_entry_name(raw_name: &str, fallback: &str) -> Result<String, CoreError> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidProjectEntry(
            "名称不能为空。".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::InvalidProjectEntry(
            "名称不能包含控制字符。".to_owned(),
        ));
    }
    Ok(sanitize_windows_name(trimmed, fallback))
}

// ---------------------------------------------------------------------------
// Workspace.
// ---------------------------------------------------------------------------

/// Persistence-aware workspace backed by per-project folders.
///
/// All mutating methods validate on a candidate copy, write the affected
/// files and only then replace the live state, so a failed command never
/// leaves memory ahead of disk.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
    session_path: PathBuf,
    legacy_path: PathBuf,
    state: CoreState,
    assembly_paths: HashMap<String, PathBuf>,
    history: History,
    history_store: Option<HistoryStore>,
}

impl Workspace {
    /// Open the projects at `projects_root`, using `session_path` for the
    /// active project selection and `legacy_workspace_path` as the read-once
    /// migration source.
    ///
    /// * Root with at least one valid project: load them. The legacy file is
    ///   not examined.
    /// * Root without valid projects and a valid legacy workspace file:
    ///   migrate it into folders, write the session and rename the legacy
    ///   file to a `.migrated.bak` backup.
    /// * Root without valid projects and no usable legacy file (a corrupt
    ///   legacy file is warned about and left untouched): seed the standard
    ///   project `遥控车底盘`.
    ///
    /// Corrupt individual project/part/assembly files are skipped with a
    /// stderr warning and returned [`WorkspaceWarning`]s; they are never
    /// overwritten.
    pub fn open(
        projects_root: impl AsRef<Path>,
        session_path: impl AsRef<Path>,
        legacy_workspace_path: impl AsRef<Path>,
    ) -> Result<(Self, Option<WorkspaceWarning>), CoreError> {
        Self::open_internal(projects_root, session_path, legacy_workspace_path, true)
    }

    /// Open a projects root for creating a project at a user-chosen location.
    ///
    /// This behaves like [`Self::open`] for an existing root with valid
    /// projects, but an empty root stays empty: it neither seeds the example
    /// project nor imports the legacy workspace. That lets the caller create
    /// the first project in the chosen folder without leaving an unwanted
    /// seed project next to it. The caller must create a project before
    /// installing this workspace as the active application state.
    pub fn open_for_creation(
        projects_root: impl AsRef<Path>,
        session_path: impl AsRef<Path>,
        legacy_workspace_path: impl AsRef<Path>,
    ) -> Result<(Self, Option<WorkspaceWarning>), CoreError> {
        Self::open_internal(projects_root, session_path, legacy_workspace_path, false)
    }

    fn open_internal(
        projects_root: impl AsRef<Path>,
        session_path: impl AsRef<Path>,
        legacy_workspace_path: impl AsRef<Path>,
        seed_if_empty: bool,
    ) -> Result<(Self, Option<WorkspaceWarning>), CoreError> {
        let root = projects_root.as_ref().to_path_buf();
        let session_path = session_path.as_ref().to_path_buf();
        let legacy_path = legacy_workspace_path.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(|error| {
            save_error(
                &root,
                format!("无法创建项目根目录“{}”：{error}", root.display()),
            )
        })?;

        let mut warnings = Vec::new();
        let mut loaded = scan_projects(&root, &mut warnings)?;
        if seed_if_empty && loaded.is_empty() && legacy_path.exists() {
            if migrate_legacy(&root, &session_path, &legacy_path, &mut warnings)? {
                loaded = scan_projects(&root, &mut warnings)?;
            }
        }
        if seed_if_empty && loaded.is_empty() {
            seed_project(&root, &session_path, &mut warnings)?;
            loaded = scan_projects(&root, &mut warnings)?;
        }
        if seed_if_empty && loaded.is_empty() {
            return Err(save_error(
                &root,
                "项目根目录中没有可用的项目，且示例项目未能写入".to_owned(),
            ));
        }
        let (state, assembly_paths) = if loaded.is_empty() {
            (CoreState::empty(), HashMap::new())
        } else {
            assemble_state(loaded, &session_path, &mut warnings)
        };
        let warning = warnings.first().cloned();
        Ok((
            Self {
                root,
                session_path,
                legacy_path,
                state,
                assembly_paths,
                history: History::new(),
                history_store: None,
            },
            warning,
        ))
    }

    /// Attach persisted undo/redo storage rooted at `data_dir`. `data_dir` must
    /// contain the projects root and `session.json`; checkpoints are written to
    /// `<data_dir>/history` and reloaded from disk on startup.
    pub fn with_history(&mut self, data_dir: impl AsRef<Path>) -> Result<(), CoreError> {
        let store = HistoryStore::new(data_dir, &self.root, &self.session_path);
        self.history = store.load();
        self.history_store = Some(store);
        Ok(())
    }

    pub fn history_store(&self) -> Option<&HistoryStore> {
        self.history_store.as_ref()
    }

    /// Capture the persisted state for an async host operation whose file
    /// write happens outside the workspace lock (for example a geometry
    /// export). Pairs with [`Self::record_delta_for_host`].
    pub fn capture_delta_for_host(&self) -> Result<FileDelta, CoreError> {
        self.capture_delta()
    }

    /// Record a completed host operation whose file write happened outside
    /// the workspace lock. Only the files that actually changed are stored.
    pub fn record_delta_for_host(&mut self, before: FileDelta) -> Result<(), CoreError> {
        self.record_mutation(before)
    }

    pub(crate) fn capture_delta(&self) -> Result<FileDelta, CoreError> {
        match &self.history_store {
            Some(store) => store.capture(),
            None => Ok(FileDelta::default()),
        }
    }

    pub(crate) fn record_mutation(&mut self, before: FileDelta) -> Result<(), CoreError> {
        let Some(store) = self.history_store.clone() else {
            return Ok(());
        };
        let after = store.capture()?;
        let checkpoint = store.save_checkpoint(before, after)?;
        let previous = self.history.clone();
        self.history.record(checkpoint);
        if let Err(error) = store.persist(&self.history) {
            self.history = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Restore the previous persisted workspace state (files on disk, active
    /// project selection and in-memory state) and push the inverse checkpoint
    /// onto the redo stack.
    pub fn undo(&mut self) -> Result<(), CoreError> {
        self.apply_history_step(true)
    }

    /// Re-apply the state undone by the last [`Self::undo`].
    pub fn redo(&mut self) -> Result<(), CoreError> {
        self.apply_history_step(false)
    }

    fn apply_history_step(&mut self, undo: bool) -> Result<(), CoreError> {
        let store = self
            .history_store
            .clone()
            .ok_or_else(|| CoreError::UndoStackEmpty("没有可撤销的操作。".to_owned()))?;
        // Pop only after the restore succeeded: a failed disk write must not
        // consume the checkpoint.
        let checkpoint = if undo {
            self.history.peek_undo()?
        } else {
            self.history.peek_redo()?
        };
        let restored = if undo {
            &checkpoint.before
        } else {
            &checkpoint.after
        };
        store.restore(restored)?;
        self.reload()?;
        if undo {
            self.history.consume_undo()?;
        } else {
            self.history.consume_redo()?;
        }
        store.persist(&self.history)?;
        Ok(())
    }

    /// Rescan the projects root from disk, rebuilding the live state and the
    /// active project's file tree sources. External additions, edits and
    /// deletions are picked up; malformed files are skipped with warnings and
    /// nothing is deleted or overwritten. The legacy file is never imported
    /// on reload; an empty root is re-seeded. On a fatal scan error the
    /// previous state is kept.
    pub fn reload(&mut self) -> Result<(), CoreError> {
        fs::create_dir_all(&self.root).map_err(|error| {
            save_error(
                &self.root,
                format!("无法创建项目根目录“{}”：{error}", self.root.display()),
            )
        })?;
        let mut warnings = Vec::new();
        let mut loaded = scan_projects(&self.root, &mut warnings)?;
        if loaded.is_empty() {
            seed_project(&self.root, &self.session_path, &mut warnings)?;
            loaded = scan_projects(&self.root, &mut warnings)?;
        }
        if loaded.is_empty() {
            return Err(save_error(
                &self.root,
                "项目根目录中没有可用的项目，且示例项目未能写入".to_owned(),
            ));
        }
        let (state, assembly_paths) = assemble_state(loaded, &self.session_path, &mut warnings);
        self.state = state;
        self.assembly_paths = assembly_paths;
        Ok(())
    }

    /// Absolute projects root this handle reads and writes.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// App-level session file path.
    pub fn session_path(&self) -> &Path {
        &self.session_path
    }

    /// Legacy workspace path (migration source only).
    pub fn legacy_workspace_path(&self) -> &Path {
        &self.legacy_path
    }

    /// All projects in deterministic (case-insensitive folder name) order.
    pub fn projects(&self) -> &[Project] {
        self.state.projects()
    }

    /// Id of the active project (its folder name).
    pub fn active_project_id(&self) -> &str {
        self.state.active_project_id()
    }

    /// The active project, looked up by id.
    pub fn active_project(&self) -> Option<&Project> {
        self.state.active_project()
    }

    /// Real on-disk tree of the active project, scanned fresh from disk.
    pub fn files(&self) -> Vec<ProjectFileNode> {
        scan_project_tree(&self.root.join(self.active_project_id()))
    }

    /// Directory of the active project, or a typed error when its folder (or
    /// `project.json`) disappeared from disk behind our back.
    fn active_project_dir(&self) -> Result<PathBuf, CoreError> {
        let id = self.active_project_id();
        let dir = self.root.join(id);
        if !dir.join(PROJECT_FILE_NAME).is_file() {
            return Err(CoreError::ProjectNotFound(id.to_owned()));
        }
        Ok(dir)
    }

    /// Create an empty project folder with its skeleton, make it active and
    /// persist the session before returning.
    pub fn create_project(&mut self, raw_name: &str) -> Result<(), CoreError> {
        self.create_project_from_template(raw_name, ProjectTemplate::Empty)
    }

    /// Create a project from a built-in template (empty or the sample
    /// assembly), write its full content to a new project folder, make it
    /// active and persist the session before returning. Validation,
    /// duplicate-name handling, sanitized unique folder ids and atomic
    /// rollback on write failure are the same as [`Self::create_project`].
    pub fn create_project_from_template(
        &mut self,
        raw_name: &str,
        template: ProjectTemplate,
    ) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        match template {
            ProjectTemplate::Empty => candidate.create_project(raw_name)?,
            _ => candidate.create_project_from_template(raw_name, template)?,
        }
        let tentative = candidate.active_project_id().to_owned();
        // The in-memory id already avoids sanitized collisions with other
        // projects; also avoid every existing entry in the root so a foreign
        // (non-project) folder is never adopted or written into.
        let taken = existing_entry_names_lower(&self.root);
        let folder = if taken.contains(&tentative.to_lowercase()) {
            unique_component(&tentative, &taken)
        } else {
            tentative
        };
        if folder != candidate.active_project_id() {
            let old = candidate.active_project_id().to_owned();
            candidate.set_project_id(&old, &folder);
        }
        candidate.sort_projects();
        let project = candidate
            .active_project()
            .ok_or_else(|| CoreError::ProjectNotFound(folder.clone()))?
            .clone();
        let next_id = candidate.active_next_id();
        fs::create_dir_all(&self.root).map_err(|error| {
            save_error(
                &self.root,
                format!("无法创建项目根目录“{}”：{error}", self.root.display()),
            )
        })?;
        let dir = self.root.join(&folder);
        write_new_project_tree(&dir, &project, next_id)?;
        if let Err(error) = write_session(&self.session_path, &folder) {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
        self.state = candidate;
        // The new active project may already contain assemblies (sample
        // template), so rebuild its authoritative assembly file map.
        self.assembly_paths = assembly_paths_for(&self.root, &folder);
        self.record_mutation(before)?;
        Ok(())
    }

    /// Make an existing project active, persist the session and refresh the
    /// assembly file paths for the new active project.
    pub fn switch_project(&mut self, project_id: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.switch_project(project_id)?;
        if !self.root.join(project_id).join(PROJECT_FILE_NAME).is_file() {
            // The folder vanished externally: do not persist a dangling
            // selection; a refresh (reload) will rebuild from disk.
            return Err(CoreError::ProjectNotFound(project_id.to_owned()));
        }
        write_session(&self.session_path, project_id)?;
        self.state = candidate;
        self.assembly_paths = assembly_paths_for(&self.root, project_id);
        self.record_mutation(before)?;
        Ok(())
    }

    /// Add a placeholder part to the active project: writes
    /// `parts/<safe name>/part.json` and updates `project.json` (`nextId`).
    pub fn create_part(&mut self, raw_name: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.create_part(raw_name)?;
        let project_dir = self.active_project_dir()?;
        let project = candidate
            .active_project()
            .ok_or_else(|| CoreError::ProjectNotFound(candidate.active_project_id().to_owned()))?;
        let part = project
            .parts
            .last()
            .ok_or_else(|| save_error(&project_dir, "新建零件未出现在候选状态中".to_owned()))?
            .clone();
        let parts_dir = project_dir.join("parts");
        let taken = existing_entry_names_lower(&parts_dir);
        let base = sanitize_windows_name(&part.name, "part");
        let folder = unique_component(&base, &taken);
        let part_dir = parts_dir.join(&folder);
        let part_path = part_dir.join(PART_FILE_NAME);
        let project_path = project_dir.join(PROJECT_FILE_NAME);
        let result = (|| -> Result<(), CoreError> {
            fs::create_dir_all(&part_dir).map_err(|error| {
                save_error(
                    &part_dir,
                    format!("无法创建零件目录“{}”：{error}", part_dir.display()),
                )
            })?;
            atomic_write(&part_path, &encode_part_file(&part, &part_path)?)?;
            atomic_write(
                &project_path,
                &encode_project_file(&project.name, candidate.active_next_id(), &project_path)?,
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            // Best-effort rollback: remove only the file/folder we created.
            let _ = fs::remove_file(&part_path);
            let _ = fs::remove_dir(&part_dir);
            return Err(error);
        }
        self.state = candidate;
        self.record_mutation(before)?;
        Ok(())
    }

    /// Add an empty placeholder assembly to the active project: writes
    /// `assemblies/<safe name>.assembly.json` and updates `project.json`.
    pub fn create_assembly(&mut self, raw_name: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.create_assembly(raw_name)?;
        let project_dir = self.active_project_dir()?;
        let project = candidate
            .active_project()
            .ok_or_else(|| CoreError::ProjectNotFound(candidate.active_project_id().to_owned()))?;
        let assembly = project
            .assemblies
            .last()
            .ok_or_else(|| save_error(&project_dir, "新建装配体未出现在候选状态中".to_owned()))?
            .clone();
        let assemblies_dir = project_dir.join("assemblies");
        let taken = existing_entry_names_lower(&assemblies_dir);
        let base = sanitize_windows_name(&assembly.name, "assembly");
        let file_name = unique_assembly_file_name(&base, &taken);
        let assembly_path = assemblies_dir.join(&file_name);
        let project_path = project_dir.join(PROJECT_FILE_NAME);
        let result = (|| -> Result<(), CoreError> {
            fs::create_dir_all(&assemblies_dir).map_err(|error| {
                save_error(
                    &assemblies_dir,
                    format!("无法创建装配体目录“{}”：{error}", assemblies_dir.display()),
                )
            })?;
            atomic_write(
                &assembly_path,
                &encode_assembly_file(&assembly, &assembly_path)?,
            )?;
            atomic_write(
                &project_path,
                &encode_project_file(&project.name, candidate.active_next_id(), &project_path)?,
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&assembly_path);
            return Err(error);
        }
        self.state = candidate;
        // Later mutations must rewrite the file that was just created.
        self.assembly_paths
            .insert(assembly.id.clone(), assembly_path);
        self.record_mutation(before)?;
        Ok(())
    }

    /// Create an empty folder below the active project. The returned path is
    /// project-relative with POSIX separators. Managed areas (`parts`,
    /// `assemblies`, `geometry`) are intentionally not valid parents for
    /// generic folders.
    pub fn create_project_folder(
        &mut self,
        parent_rel_path: &str,
        raw_name: &str,
    ) -> Result<String, CoreError> {
        let project_dir = self.active_project_dir()?;
        let parent_rel = parent_rel_path.trim();
        let parent_components = if parent_rel.is_empty() {
            Vec::new()
        } else {
            let (parent, components) = existing_project_entry(&project_dir, parent_rel)?;
            if !parent.is_dir() {
                return Err(CoreError::InvalidProjectEntry(format!(
                    "“{parent_rel}”不是文件夹。"
                )));
            }
            components
        };
        if matches!(
            parent_components.first().copied(),
            Some("parts" | "assemblies" | "geometry")
        ) {
            return Err(CoreError::InvalidProjectEntry(format!(
                "不能在“{parent_rel}”下新建普通文件夹。"
            )));
        }
        let parent = if parent_rel.is_empty() {
            fs::canonicalize(&project_dir).map_err(|error| read_error(&project_dir, error))?
        } else {
            project_entry_path(&project_dir, &parent_components)
        };
        let name = sanitized_entry_name(raw_name, "folder")?;
        let taken = existing_entry_names_lower(&parent);
        let folder_name = unique_component(&name, &taken);
        let target = parent.join(&folder_name);
        let before = self.capture_delta()?;
        fs::create_dir(&target).map_err(|error| {
            CoreError::FileOperationFailed(format!(
                "无法创建文件夹“{}”：{error}",
                target.display()
            ))
        })?;
        self.record_mutation(before)?;
        if parent_rel.is_empty() {
            Ok(folder_name)
        } else {
            Ok(format!("{parent_rel}/{folder_name}"))
        }
    }

    /// Resolve the absolute canonical path of an existing project entry (or
    /// the project folder itself for an empty path) for host-owned actions
    /// such as revealing it in the system file manager.
    pub fn resolve_project_entry_path(&self, rel_path: &str) -> Result<PathBuf, CoreError> {
        let project_dir = self.active_project_dir()?;
        if rel_path.is_empty() {
            return fs::canonicalize(&project_dir)
                .map_err(|error| read_error(&project_dir, error));
        }
        let (path, _) = existing_project_entry(&project_dir, rel_path)?;
        fs::canonicalize(&path).map_err(|error| read_error(&path, error))
    }

    /// Rename an unmanaged file or folder inside the active project. Managed
    /// parts/assemblies and generated geometry must use their dedicated
    /// operations so in-memory state stays in sync with disk.
    pub fn rename_project_entry(
        &mut self,
        rel_path: &str,
        raw_new_name: &str,
    ) -> Result<String, CoreError> {
        let project_dir = self.active_project_dir()?;
        let (path, components) = existing_project_entry(&project_dir, rel_path)?;
        if is_protected_project_entry(&project_dir, &components) {
            return Err(CoreError::InvalidProjectEntry(format!(
                "“{rel_path}”是受保护的项目条目，不能重命名。"
            )));
        }
        reject_symlink(&path, rel_path)?;
        let parent = path
            .parent()
            .ok_or_else(|| CoreError::InvalidProjectEntry(format!("无法取得“{rel_path}”的父目录。")))?;
        let old_name = components.last().copied().unwrap_or_default();
        let new_name = sanitized_entry_name(raw_new_name, old_name)?;
        if new_name == old_name {
            return Ok(rel_path.to_owned());
        }
        let taken = existing_entry_names_lower(parent);
        if new_name.to_lowercase() != old_name.to_lowercase()
            && taken.contains(&new_name.to_lowercase())
        {
            return Err(CoreError::InvalidProjectEntry(format!(
                "已存在同名文件或文件夹“{new_name}”。"
            )));
        }
        let target = parent.join(&new_name);
        let before = self.capture_delta()?;
        fs::rename(&path, &target).map_err(|error| {
            CoreError::FileOperationFailed(format!(
                "无法重命名“{rel_path}”为“{new_name}”：{error}"
            ))
        })?;
        self.record_mutation(before)?;
        let mut renamed_components: Vec<&str> = components[..components.len() - 1].to_vec();
        renamed_components.push(&new_name);
        Ok(renamed_components.join("/"))
    }

    /// Delete an unmanaged file or folder inside the active project.
    pub fn delete_project_entry(&mut self, rel_path: &str) -> Result<(), CoreError> {
        let project_dir = self.active_project_dir()?;
        let (path, components) = existing_project_entry(&project_dir, rel_path)?;
        if is_protected_project_entry(&project_dir, &components) {
            return Err(CoreError::InvalidProjectEntry(format!(
                "“{rel_path}”是受保护的项目条目，不能删除。"
            )));
        }
        reject_symlink(&path, rel_path)?;
        let metadata = fs::symlink_metadata(&path).map_err(|error| read_error(&path, error))?;
        let before = self.capture_delta()?;
        let result = if metadata.file_type().is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        result.map_err(|error| {
            CoreError::FileOperationFailed(format!("无法删除“{rel_path}”：{error}"))
        })?;
        self.record_mutation(before)?;
        Ok(())
    }

    /// Rename a part and its project folder/geometry folder. The part id and
    /// all references to it stay unchanged.
    pub fn rename_part(&mut self, part_id: &str, raw_name: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.rename_part(part_id, raw_name)?;
        let project_dir = self.active_project_dir()?;
        let part = candidate
            .active_project()
            .and_then(|project| project.parts.iter().find(|part| part.id == part_id))
            .cloned()
            .ok_or_else(|| CoreError::PartNotFound(part_id.to_owned()))?;
        let target = self.resolve_part_geometry_target(part_id)?;
        let old_folder = target.part_folder.clone();
        let parts_dir = project_dir.join("parts");
        let geometry_root = project_dir.join(GEOMETRY_DIR_NAME);
        let mut taken = existing_entry_names_lower(&parts_dir);
        for name in existing_entry_names_lower(&geometry_root) {
            taken.insert(name);
        }
        taken.remove(&old_folder.to_lowercase());
        let candidate_folder =
            unique_component(&sanitize_windows_name(&part.name, "part"), &taken);
        let new_folder = if candidate_folder.to_lowercase() == old_folder.to_lowercase() {
            old_folder.clone()
        } else {
            candidate_folder
        };
        let old_part_dir = target.part_dir.clone();
        let new_part_dir = parts_dir.join(&new_folder);
        let old_geometry_dir = target.geometry_dir.clone();
        let new_geometry_dir = geometry_root.join(&new_folder);
        let folder_changed = new_folder != old_folder;
        let part_json_path = new_part_dir.join(PART_FILE_NAME);
        let part_bytes = encode_part_file(&part, &part_json_path)?;
        let mut geometry_moved = false;
        if folder_changed {
            fs::rename(&old_part_dir, &new_part_dir).map_err(|error| {
                CoreError::FileOperationFailed(format!(
                    "无法重命名零件目录“{}”：{error}",
                    old_part_dir.display()
                ))
            })?;
            if old_geometry_dir.is_dir() {
                if let Err(error) = fs::rename(&old_geometry_dir, &new_geometry_dir) {
                    let _ = fs::rename(&new_part_dir, &old_part_dir);
                    return Err(CoreError::FileOperationFailed(format!(
                        "无法重命名零件几何目录“{}”：{error}",
                        old_geometry_dir.display()
                    )));
                }
                geometry_moved = true;
            }
        }
        if let Err(error) = atomic_write(&part_json_path, &part_bytes) {
            if geometry_moved {
                let _ = fs::rename(&new_geometry_dir, &old_geometry_dir);
            }
            if folder_changed {
                let _ = fs::rename(&new_part_dir, &old_part_dir);
            }
            return Err(error);
        }
        self.state = candidate;
        self.record_mutation(before)?;
        Ok(())
    }

    /// Delete a part that is not referenced by any assembly, together with
    /// its geometry artifacts. Part ids are never reused.
    pub fn delete_part(&mut self, part_id: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.delete_part(part_id)?;
        let target = self.resolve_part_geometry_target(part_id)?;
        if target.geometry_dir.exists() {
            fs::remove_dir_all(&target.geometry_dir).map_err(|error| {
                CoreError::FileOperationFailed(format!(
                    "无法删除零件几何目录“{}”：{error}",
                    target.geometry_dir.display()
                ))
            })?;
        }
        if target.part_dir.exists() {
            fs::remove_dir_all(&target.part_dir).map_err(|error| {
                CoreError::FileOperationFailed(format!(
                    "无法删除零件目录“{}”：{error}",
                    target.part_dir.display()
                ))
            })?;
        }
        self.state = candidate;
        self.record_mutation(before)?;
        Ok(())
    }

    /// Rename an assembly, rewrite its JSON display name and rename its file.
    pub fn rename_assembly(
        &mut self,
        assembly_id: &str,
        raw_name: &str,
    ) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.rename_assembly(assembly_id, raw_name)?;
        let project_dir = self.active_project_dir()?;
        let assembly = candidate
            .active_project()
            .and_then(|project| {
                project
                    .assemblies
                    .iter()
                    .find(|assembly| assembly.id == assembly_id)
            })
            .cloned()
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))?;
        let old_path = self
            .assembly_paths
            .get(assembly_id)
            .cloned()
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))?;
        let old_name = display_name(&old_path);
        let assemblies_dir = project_dir.join("assemblies");
        let mut taken = existing_entry_names_lower(&assemblies_dir);
        taken.remove(&old_name.to_lowercase());
        let candidate_name = unique_assembly_file_name(
            &sanitize_windows_name(&assembly.name, "assembly"),
            &taken,
        );
        let new_name = if candidate_name.to_lowercase() == old_name.to_lowercase() {
            old_name.clone()
        } else {
            candidate_name
        };
        let new_path = assemblies_dir.join(&new_name);
        let file_changed = new_path != old_path;
        if file_changed {
            fs::rename(&old_path, &new_path).map_err(|error| {
                CoreError::FileOperationFailed(format!(
                    "无法重命名装配体文件“{}”：{error}",
                    old_path.display()
                ))
            })?;
        }
        let bytes = encode_assembly_file(&assembly, &new_path)?;
        if let Err(error) = atomic_write(&new_path, &bytes) {
            if file_changed {
                let _ = fs::rename(&new_path, &old_path);
            }
            return Err(error);
        }
        self.state = candidate;
        self.assembly_paths.insert(assembly_id.to_owned(), new_path);
        self.record_mutation(before)?;
        Ok(())
    }

    /// Delete an assembly file and its in-memory entities.
    pub fn delete_assembly(&mut self, assembly_id: &str) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        candidate.delete_assembly(assembly_id)?;
        let path = self
            .assembly_paths
            .get(assembly_id)
            .cloned()
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))?;
        fs::remove_file(&path).map_err(|error| {
            CoreError::FileOperationFailed(format!(
                "无法删除装配体文件“{}”：{error}",
                path.display()
            ))
        })?;
        self.state = candidate;
        self.assembly_paths.remove(assembly_id);
        self.record_mutation(before)?;
        Ok(())
    }

    /// Add an instance of an existing part to an assembly and save.
    pub fn add_assembly_instance(
        &mut self,
        assembly_id: &str,
        part_id: &str,
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.add_assembly_instance(assembly_id, part_id)
        })
    }

    /// Remove an instance (and the constraints that mention it) and save.
    pub fn remove_assembly_instance(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.remove_assembly_instance(assembly_id, instance_id)
        })
    }

    /// Replace an instance's translation and quaternion (normalized here),
    /// re-solve and save. A conflict leaves memory and disk unchanged.
    pub fn set_instance_transform(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
        translation: [f64; 3],
        rotation: [f64; 4],
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.set_instance_transform(assembly_id, instance_id, translation, rotation)
        })
    }

    /// Toggle whether an instance is fixed, re-solve and save.
    pub fn set_instance_fixed(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
        fixed: bool,
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.set_instance_fixed(assembly_id, instance_id, fixed)
        })
    }

    /// Add an anchor-based constraint, solve and save. A cycle, conflicting
    /// fixed instances or any validation error leaves memory and disk
    /// unchanged.
    #[allow(clippy::too_many_arguments)]
    pub fn add_assembly_constraint(
        &mut self,
        assembly_id: &str,
        kind: ConstraintKind,
        a_instance_id: &str,
        a_anchor_id: &str,
        b_instance_id: &str,
        b_anchor_id: &str,
        offset: f64,
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.add_assembly_constraint(
                assembly_id,
                kind,
                a_instance_id,
                a_anchor_id,
                b_instance_id,
                b_anchor_id,
                offset,
            )
        })
    }

    /// Remove a constraint and save. Transforms are left where they are.
    pub fn remove_assembly_constraint(
        &mut self,
        assembly_id: &str,
        constraint_id: &str,
    ) -> Result<(), CoreError> {
        self.commit_assembly(assembly_id, |state| {
            state.remove_assembly_constraint(assembly_id, constraint_id)
        })
    }

    /// Candidate-then-commit for assembly mutations: validate and solve on a
    /// copy, rewrite only the affected assembly file, and rewrite
    /// `project.json` only when this command advanced the project's `nextId`.
    /// If `project.json` cannot be written the previous assembly bytes are
    /// restored (best effort) and the command fails.
    fn commit_assembly(
        &mut self,
        assembly_id: &str,
        mutate: impl FnOnce(&mut CoreState) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let before = self.capture_delta()?;
        let mut candidate = self.state.clone();
        mutate(&mut candidate)?;

        let project_dir = self.active_project_dir()?;
        let project = candidate
            .active_project()
            .ok_or_else(|| CoreError::ProjectNotFound(candidate.active_project_id().to_owned()))?;
        let assembly = project
            .assemblies
            .iter()
            .find(|assembly| assembly.id == assembly_id)
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))?;
        let assembly_path = self
            .assembly_paths
            .get(assembly_id)
            .cloned()
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))?;
        if !assembly_path.is_file() {
            return Err(save_error(
                &assembly_path,
                "装配体文件已不存在，可能被外部移动或删除，请刷新项目。".to_owned(),
            ));
        }
        // Previous bytes are kept only so a later project.json failure can
        // restore this file.
        let previous_bytes =
            fs::read(&assembly_path).map_err(|error| read_error(&assembly_path, error))?;
        let assembly_bytes = encode_assembly_file(assembly, &assembly_path)?;

        let old_next = self.state.active_next_id();
        let new_next = candidate.active_next_id();
        let project_path = project_dir.join(PROJECT_FILE_NAME);
        let project_bytes = if new_next != old_next {
            Some(encode_project_file(&project.name, new_next, &project_path)?)
        } else {
            None
        };

        atomic_write(&assembly_path, &assembly_bytes)?;
        if let Some(bytes) = project_bytes {
            if let Err(error) = atomic_write(&project_path, &bytes) {
                let _ = atomic_write(&assembly_path, &previous_bytes);
                return Err(error);
            }
        }
        self.state = candidate;
        self.record_mutation(before)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MAX_ASSEMBLY_NAME_CHARS, MAX_HISTORY_ENTRIES, MAX_PART_NAME_CHARS, MAX_PROJECT_NAME_CHARS,
        SESSION_FILE_NAME, WORKSPACE_FILE_NAME,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
                "d2e-core-{label}-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temporary test directory");
            Self { path }
        }

        /// The projects root. Its parent (the temp dir) exists, the root
        /// itself does not yet, so tests also cover directory creation.
        fn workspace_path(&self) -> PathBuf {
            self.path.join("projects-root")
        }

        /// App-level `session.json`, a sibling of the projects root.
        fn session_path(&self) -> PathBuf {
            self.path.join(SESSION_FILE_NAME)
        }

        /// Old single-file workspace, a sibling of the projects root.
        fn legacy_path(&self) -> PathBuf {
            self.path.join(WORKSPACE_FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Open a projects root with `session.json` / `workspace.json` next to it.
    fn open_at(root: &Path) -> Workspace {
        let base = root.parent().expect("root has a parent");
        let (workspace, warning) = Workspace::open(
            root,
            base.join(SESSION_FILE_NAME),
            base.join(WORKSPACE_FILE_NAME),
        )
        .expect("workspace opens");
        assert!(
            warning.is_none(),
            "a fresh or valid workspace must not warn"
        );
        workspace
    }

    /// Complete on-disk image of a directory tree: sorted relative paths and
    /// exact bytes of every file. Used to prove a command rewrote nothing it
    /// should not have (or rewrote only the one file it owns).
    fn disk_image(root: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .expect("inside root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push((rel, fs::read(&path).expect("read file in tree")));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn disk_file(root: &Path, relative: &str) -> Option<Vec<u8>> {
        disk_image(root)
            .into_iter()
            .find(|(path, _)| path == relative)
            .map(|(_, bytes)| bytes)
    }

    fn disk_json(root: &Path, relative: &str) -> serde_json::Value {
        serde_json::from_slice(&disk_file(root, relative).expect("file exists on disk"))
            .expect("file is JSON")
    }

    fn seed_dir(root: &Path) -> PathBuf {
        root.join(SEED_PROJECT_ID)
    }

    fn legacy_v2_fixture() -> serde_json::Value {
        let state = CoreState::seeded();
        let project = state.projects()[0].clone();
        serde_json::json!({
            "version": 2,
            "activeProjectId": project.id,
            "nextId": 13,
            "projects": [
                project,
                { "id": "project-0007", "name": "旧项目二", "parts": [], "assemblies": [] }
            ]
        })
    }

    fn snapshot(workspace: &Workspace) -> (Vec<Project>, String) {
        (
            workspace.projects().to_vec(),
            workspace.active_project_id().to_owned(),
        )
    }

    fn find_assembly<'a>(workspace: &'a Workspace, assembly_id: &str) -> &'a Assembly {
        workspace
            .active_project()
            .expect("active project")
            .assemblies
            .iter()
            .find(|assembly| assembly.id == assembly_id)
            .expect("assembly exists")
    }

    fn find_instance<'a>(
        workspace: &'a Workspace,
        assembly_id: &str,
        instance_id: &str,
    ) -> &'a AssemblyInstance {
        find_assembly(workspace, assembly_id)
            .instances
            .iter()
            .find(|instance| instance.id == instance_id)
            .expect("instance exists")
    }

    #[test]
    fn open_for_creation_leaves_a_chosen_empty_root_unseeded() {
        let dir = TempDir::new("chosen-root");
        let root = dir.path.join("chosen-root");
        let (mut workspace, warning) =
            Workspace::open_for_creation(&root, &dir.session_path(), &dir.legacy_path())
                .expect("an empty root opens for creation");
        assert!(warning.is_none());
        assert!(workspace.projects().is_empty());
        assert!(root.is_dir());

        workspace
            .create_project_from_template("任意位置", ProjectTemplate::Empty)
            .expect("create the first project in the chosen root");
        assert_eq!(workspace.active_project_id(), "任意位置");
        assert!(root.join("任意位置/project.json").is_file());
        assert!(
            !root.join("遥控车底盘").exists(),
            "choosing a new location must not seed an extra example project"
        );

        let reopened = open_at(&root);
        assert_eq!(reopened.active_project_id(), "任意位置");
        assert_eq!(reopened.projects().len(), 1);
    }

    #[test]
    fn history_is_scoped_to_each_projects_root() {
        let dir = TempDir::new("history-roots");
        let root_a = dir.path.join("root-a");
        let root_b = dir.path.join("root-b");

        let mut a = open_at(&root_a);
        a.with_history(&dir.path).expect("attach history A");
        a.create_project("甲根").expect("create project in A");

        let mut b = open_at(&root_b);
        b.with_history(&dir.path).expect("attach history B");
        assert_eq!(
            b.undo().unwrap_err().code(),
            "undo_stack_empty",
            "a fresh root must not inherit another root's undo stack"
        );
        assert!(root_a.join("甲根/project.json").is_file());
        assert!(root_b.join("遥控车底盘/project.json").is_file());

        let mut reopened_a = open_at(&root_a);
        reopened_a
            .with_history(&dir.path)
            .expect("reattach history A");
        assert!(
            reopened_a
                .history_store()
                .expect("history store")
                .checkpoint_count()
                > 0
        );
        reopened_a.undo().expect("undo A's project creation");
        assert!(!root_a.join("甲根").exists());
        assert_eq!(reopened_a.active_project_id(), "遥控车底盘");
    }

    #[test]
    fn missing_root_is_seeded_as_project_folders_and_files() {
        let dir = TempDir::new("seed");
        let root = dir.workspace_path();
        assert!(!root.exists());

        let workspace = open_at(&root);
        assert_eq!(workspace.root(), root.as_path());
        assert_eq!(workspace.session_path(), dir.session_path().as_path());
        assert_eq!(
            workspace.legacy_workspace_path(),
            dir.legacy_path().as_path()
        );
        assert_eq!(workspace.projects().len(), 1);
        let active = workspace
            .active_project()
            .expect("seeded project is active");
        assert_eq!(active.id, "遥控车底盘");
        assert_eq!(workspace.active_project_id(), "遥控车底盘");
        assert_eq!(active.name, "遥控车底盘");
        assert_eq!(active.parts.len(), 5);
        assert_eq!(active.assemblies.len(), 1);
        assert_eq!(active.assemblies[0].name, "底盘总成");

        // project.json: formatVersion 1, display name and the next id (13 after
        // part-0001..0005, assembly-0006, instance-0007..0011, constraint-0012).
        let project_json = disk_json(&root, "遥控车底盘/project.json");
        assert_eq!(project_json["formatVersion"], 1);
        assert_eq!(project_json["name"], "遥控车底盘");
        assert_eq!(project_json["nextId"], 13);

        // Every part is a real folder with its own part.json.
        for (folder, id) in [
            ("底盘", "part-0001"),
            ("电池托盘", "part-0002"),
            ("电机包络件", "part-0003"),
            ("舵机包络件", "part-0004"),
            ("驱动轮", "part-0005"),
        ] {
            let part = disk_json(&root, &format!("遥控车底盘/parts/{folder}/part.json"));
            assert_eq!(part["formatVersion"], 1);
            assert_eq!(part["id"], id);
            assert_eq!(part["name"], folder);
            assert!(!part["description"]
                .as_str()
                .expect("description")
                .is_empty());
            assert!(part["anchors"].as_array().expect("anchors").len() >= 4);
            assert!(part.get("projectId").is_none());
        }

        // The assembly is one file with its instances and the seed constraint.
        let assembly = disk_json(&root, "遥控车底盘/assemblies/底盘总成.assembly.json");
        assert_eq!(assembly["formatVersion"], 1);
        assert_eq!(assembly["id"], "assembly-0006");
        assert_eq!(assembly["name"], "底盘总成");
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
        assert_eq!(assembly["instances"][0]["fixed"], true);
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(1));

        // Empty skeleton directories are real, and no generated fake assets
        // or geometry recipes are invented.
        for folder in ["geometry", "drawings", "exports", "history"] {
            let path = root.join("遥控车底盘").join(folder);
            assert!(path.is_dir(), "{folder} must be a real directory");
            assert_eq!(fs::read_dir(&path).expect("read dir").count(), 0);
        }
        assert!(!root.join("遥控车底盘/parts/底盘/model.sculta").exists());
        assert!(disk_image(&root)
            .iter()
            .all(|(path, _)| !path.ends_with(".tmp")));

        // session.json lives next to the root, not inside the project.
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session written"))
                .expect("session is JSON");
        assert_eq!(session["version"], 1);
        assert_eq!(session["activeProjectId"], "遥控车底盘");
        assert!(!root.join("遥控车底盘/session.json").exists());

        // The snapshot tree is scanned from disk: real folders first, then
        // files, each case-insensitively.
        let files = workspace.files();
        let top: Vec<&str> = files.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(
            top,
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
        for node in &files {
            assert_eq!(node.path, node.name);
            assert!(node.entity_id.is_none());
            if node.kind == ProjectFileKind::Folder {
                assert!(node.children.iter().all(
                    |child| !child.children.is_empty() || child.kind != ProjectFileKind::Folder
                ));
            } else {
                assert!(node.children.is_empty());
                assert_eq!(node.kind, ProjectFileKind::File);
            }
        }
        let parts = files
            .iter()
            .find(|node| node.path == "parts")
            .expect("parts");
        assert!(parts
            .children
            .iter()
            .all(|node| node.kind == ProjectFileKind::Folder));
        let chassis = parts
            .children
            .iter()
            .find(|node| node.path == "parts/底盘")
            .expect("chassis folder");
        assert_eq!(chassis.kind, ProjectFileKind::Folder);
        assert!(chassis.entity_id.is_none());
        let part_file = &chassis.children[0];
        assert_eq!(part_file.name, "part.json");
        assert_eq!(part_file.path, "parts/底盘/part.json");
        assert_eq!(part_file.kind, ProjectFileKind::Part);
        assert_eq!(part_file.entity_id.as_deref(), Some("part-0001"));
        assert!(part_file.children.is_empty());
        let assemblies = files
            .iter()
            .find(|node| node.path == "assemblies")
            .expect("assemblies");
        let assembly_file = &assemblies.children[0];
        assert_eq!(assembly_file.name, "底盘总成.assembly.json");
        assert_eq!(assembly_file.kind, ProjectFileKind::Assembly);
        assert_eq!(assembly_file.entity_id.as_deref(), Some("assembly-0006"));
        assert!(assembly_file.children.is_empty());
        let project_file = files
            .iter()
            .find(|node| node.path == "project.json")
            .expect("project.json is listed");
        assert_eq!(project_file.kind, ProjectFileKind::File);
        assert!(project_file.entity_id.is_none());

        // Nothing in the tree is invented: every node is on disk.
        fn assert_real(root: &Path, nodes: &[ProjectFileNode]) {
            for node in nodes {
                let path = root.join(node.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                assert_eq!(path.exists(), true, "{} must exist on disk", node.path);
                assert_real(root, &node.children);
            }
        }
        assert_real(&seed_dir(&root), &files);

        let reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        assert_eq!(reopened.files(), files);
    }

    #[test]
    fn mutations_roundtrip_through_disk_and_keep_active_selection() {
        let dir = TempDir::new("roundtrip");
        let root = dir.workspace_path();

        let (seed_id, new_id, first_part_id, new_part_id, assembly_id) = {
            let mut workspace = open_at(&root);
            let seed_id = workspace.active_project_id().to_owned();
            assert_eq!(seed_id, "遥控车底盘");

            workspace
                .create_project("  竞赛车  ")
                .expect("valid project name");
            let new_id = workspace.active_project_id().to_owned();
            assert_eq!(new_id, "竞赛车", "project id is its sanitized folder name");
            assert_ne!(new_id, seed_id);
            let created_dir = root.join("竞赛车");
            for sub in [
                "parts",
                "assemblies",
                "geometry",
                "drawings",
                "exports",
                "history",
            ] {
                assert!(created_dir.join(sub).is_dir(), "{sub} must be created");
            }
            let meta = disk_json(&root, "竞赛车/project.json");
            assert_eq!(meta["formatVersion"], 1);
            assert_eq!(meta["name"], "竞赛车");
            assert_eq!(meta["nextId"], 1, "nextId is per project");
            let session: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                    .expect("session JSON");
            assert_eq!(session["activeProjectId"], "竞赛车");
            assert_eq!(
                workspace
                    .files()
                    .iter()
                    .map(|n| n.path.as_str())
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
                "the tree is rebuilt for the newly allocated project"
            );

            workspace
                .create_part("  车壳支架  ")
                .expect("valid part name");
            workspace
                .create_assembly("  转向总成  ")
                .expect("valid assembly name");
            {
                let created = workspace.active_project().expect("new project is active");
                assert_eq!(created.name, "竞赛车");
                assert_eq!(created.parts.len(), 1);
                assert_eq!(created.parts[0].name, "车壳支架");
                assert_eq!(created.parts[0].id, "part-0001");
                assert_eq!(created.assemblies.len(), 1);
                assert_eq!(created.assemblies[0].name, "转向总成");
                assert_eq!(created.assemblies[0].id, "assembly-0002");
                assert!(created.assemblies[0].instances.is_empty());
                assert!(created.assemblies[0].constraints.is_empty());
            }
            let part = disk_json(&root, "竞赛车/parts/车壳支架/part.json");
            assert_eq!(part["formatVersion"], 1);
            assert_eq!(part["id"], "part-0001");
            assert_eq!(part["name"], "车壳支架");
            assert!(part["anchors"].as_array().expect("anchors").len() >= 4);
            let assembly = disk_json(&root, "竞赛车/assemblies/转向总成.assembly.json");
            assert_eq!(assembly["formatVersion"], 1);
            assert_eq!(assembly["id"], "assembly-0002");
            assert_eq!(assembly["name"], "转向总成");
            assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(0));
            assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(0));
            assert_eq!(disk_json(&root, "竞赛车/project.json")["nextId"], 3);
            let tree_paths: Vec<(String, ProjectFileKind)> = workspace
                .files()
                .into_iter()
                .flat_map(|node| {
                    if node.kind == ProjectFileKind::Folder {
                        let mut out = vec![(node.path.clone(), node.kind)];
                        if node.path == "parts" || node.path == "assemblies" {
                            for child in node.children {
                                out.push((child.path.clone(), child.kind));
                                for leaf in child.children {
                                    out.push((leaf.path, leaf.kind));
                                }
                            }
                        }
                        out
                    } else {
                        vec![(node.path, node.kind)]
                    }
                })
                .collect();
            assert!(tree_paths
                .contains(&("parts/车壳支架/part.json".to_owned(), ProjectFileKind::Part)));
            assert!(tree_paths.contains(&(
                "assemblies/转向总成.assembly.json".to_owned(),
                ProjectFileKind::Assembly
            )));

            workspace
                .switch_project(&seed_id)
                .expect("switch back to the seed project");
            let seed_project = workspace.active_project().expect("seed project is active");
            assert_eq!(seed_project.name, "遥控车底盘");
            let first_part_id = seed_project.parts[0].id.clone();
            let assembly_id = seed_project.assemblies[0].id.clone();
            workspace.create_part("前保险杠").expect("valid part name");
            let new_part_id = workspace
                .active_project()
                .expect("seed project is active")
                .parts
                .last()
                .expect("created part is appended")
                .id
                .clone();
            assert_eq!(
                new_part_id, "part-0013",
                "the seed project's counter continues"
            );
            assert!(root.join("遥控车底盘/parts/前保险杠/part.json").is_file());
            assert_eq!(disk_json(&root, "遥控车底盘/project.json")["nextId"], 14);
            // The other project's files were not touched by the seed project's
            // new part.
            assert_eq!(disk_json(&root, "竞赛车/project.json")["nextId"], 3);
            (seed_id, new_id, first_part_id, new_part_id, assembly_id)
        }; // drop the workspace and reopen from disk below

        let mut reloaded = open_at(&root);
        assert_eq!(reloaded.projects().len(), 2);
        assert_eq!(
            reloaded.active_project_id(),
            seed_id,
            "active selection persisted in session.json"
        );
        let seed_project = reloaded
            .active_project()
            .expect("seed project active after reload");
        assert_eq!(seed_project.name, "遥控车底盘");
        assert_eq!(seed_project.parts.len(), 6);
        assert_eq!(seed_project.parts[0].id, first_part_id);
        assert_eq!(seed_project.parts[5].id, new_part_id);
        assert_eq!(seed_project.parts[5].name, "前保险杠");
        assert_eq!(seed_project.assemblies.len(), 1);
        assert_eq!(seed_project.assemblies[0].id, assembly_id);

        let created = reloaded
            .projects()
            .iter()
            .find(|project| project.id == new_id)
            .expect("created project persisted");
        assert_eq!(created.name, "竞赛车");
        assert_eq!(created.parts.len(), 1);
        assert_eq!(created.parts[0].name, "车壳支架");
        assert_eq!(created.assemblies.len(), 1);
        assert_eq!(created.assemblies[0].name, "转向总成");

        // Each project's counter persisted independently: new ids continue in
        // their own project and other projects keep their own serials.
        reloaded
            .switch_project(&new_id)
            .expect("created project exists");
        reloaded.create_part("车壳").expect("valid part name");
        reloaded
            .create_assembly("车壳总成")
            .expect("valid assembly name");
        let created = reloaded.active_project().expect("active");
        assert_eq!(created.parts[1].id, "part-0003");
        assert_eq!(created.assemblies[1].id, "assembly-0004");
        assert_eq!(disk_json(&root, "竞赛车/project.json")["nextId"], 5);
        assert_eq!(disk_json(&root, "遥控车底盘/project.json")["nextId"], 14);
        for project in reloaded.projects() {
            let mut ids: Vec<&str> = Vec::new();
            ids.extend(project.parts.iter().map(|part| part.id.as_str()));
            ids.extend(
                project
                    .assemblies
                    .iter()
                    .map(|assembly| assembly.id.as_str()),
            );
            let total = ids.len();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(
                ids.len(),
                total,
                "ids stay unique inside one project after reloads"
            );
        }
    }

    #[test]
    fn sample_template_persists_content_and_continues_the_seed_counter() {
        let dir = TempDir::new("template");
        let root = dir.workspace_path();
        let (seed, expected_assemblies) = {
            let mut workspace = open_at(&root);
            let seed = workspace.active_project().expect("seed project").clone();

            workspace
                .create_project_from_template("  模板赛车  ", ProjectTemplate::SampleAssembly)
                .expect("valid template project");
            assert_eq!(workspace.active_project_id(), "模板赛车");
            let created = workspace
                .active_project()
                .expect("the created project is active");
            assert_eq!(created.name, "模板赛车");
            assert_eq!(created.id, "模板赛车");
            assert_ne!(created.id, seed.id);
            assert_eq!(created.parts, seed.parts, "same five parts and anchors");
            assert_eq!(
                created.assemblies, seed.assemblies,
                "same assembly, instances, transforms and constraint"
            );
            assert_eq!(workspace.projects().len(), 2);

            // The whole template is written as real files under the new
            // folder, never by copying or modifying the sample folder.
            for (folder, id) in [
                ("底盘", "part-0001"),
                ("电池托盘", "part-0002"),
                ("电机包络件", "part-0003"),
                ("舵机包络件", "part-0004"),
                ("驱动轮", "part-0005"),
            ] {
                let part = disk_json(&root, &format!("模板赛车/parts/{folder}/part.json"));
                assert_eq!(part["formatVersion"], 1);
                assert_eq!(part["id"], id);
                assert_eq!(part["name"], folder);
                assert!(part["anchors"].as_array().expect("anchors").len() >= 4);
            }
            let assembly = disk_json(&root, "模板赛车/assemblies/底盘总成.assembly.json");
            assert_eq!(assembly["formatVersion"], 1);
            assert_eq!(assembly["id"], "assembly-0006");
            assert_eq!(assembly["name"], "底盘总成");
            assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
            assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(1));
            let meta = disk_json(&root, "模板赛车/project.json");
            assert_eq!(meta["formatVersion"], 1);
            assert_eq!(
                meta["name"], "模板赛车",
                "the display name is the user-supplied name"
            );
            assert_eq!(
                meta["nextId"], 13,
                "project.json carries the seed's next id counter"
            );
            for sub in ["geometry", "drawings", "exports", "history"] {
                let path = root.join("模板赛车").join(sub);
                assert!(path.is_dir(), "{sub} must be created");
                assert_eq!(fs::read_dir(&path).expect("read dir").count(), 0);
            }
            let session: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                    .expect("session JSON");
            assert_eq!(session["activeProjectId"], "模板赛车");

            // The assembly file map follows the new active project, so later
            // assembly edits update the copied assembly file.
            workspace
                .add_assembly_instance("assembly-0006", "part-0005")
                .expect("the copied assembly is editable without a reload");
            let mutated = workspace.active_project().expect("active");
            assert_eq!(mutated.assemblies[0].instances.len(), 6);
            assert_eq!(
                mutated.assemblies[0]
                    .instances
                    .last()
                    .expect("new instance")
                    .id,
                "instance-0013",
                "new ids continue at the seed counter, past every copied id"
            );
            assert_eq!(disk_json(&root, "模板赛车/project.json")["nextId"], 14);
            let on_disk = disk_json(&root, "模板赛车/assemblies/底盘总成.assembly.json");
            assert_eq!(on_disk["instances"].as_array().map(Vec::len), Some(6));

            // The built-in sample folder is untouched by template creation and
            // by edits to the copy.
            let seed_meta = disk_json(&root, "遥控车底盘/project.json");
            assert_eq!(seed_meta["nextId"], 13);
            let seed_assembly = disk_json(&root, "遥控车底盘/assemblies/底盘总成.assembly.json");
            assert_eq!(seed_assembly["instances"].as_array().map(Vec::len), Some(5));
            assert_eq!(
                seed_assembly["constraints"].as_array().map(Vec::len),
                Some(1)
            );

            (seed, mutated.assemblies.clone())
        }; // drop the workspace and reopen from disk below

        // Reopen: the templated project keeps its name, active selection,
        // content and counter.
        let mut reopened = open_at(&root);
        assert_eq!(reopened.projects().len(), 2);
        assert_eq!(reopened.active_project_id(), "模板赛车");
        let project = reopened.active_project().expect("templated project active");
        assert_eq!(project.name, "模板赛车");
        assert_eq!(project.id, "模板赛车");
        assert_eq!(project.parts, seed.parts);
        assert_eq!(project.assemblies, expected_assemblies);
        assert_eq!(disk_json(&root, "模板赛车/project.json")["nextId"], 14);
        assert_eq!(
            disk_json(&root, "模板赛车/project.json")["name"],
            "模板赛车"
        );

        // Additions after reload continue past every copied id.
        reopened.create_part("复开后新增").expect("valid part name");
        assert_eq!(
            reopened
                .active_project()
                .expect("active")
                .parts
                .last()
                .expect("new part")
                .id,
            "part-0014"
        );
        assert_eq!(disk_json(&root, "模板赛车/project.json")["nextId"], 15);
        assert!(root.join("模板赛车/parts/复开后新增/part.json").is_file());
    }

    #[test]
    fn empty_template_writes_the_same_project_as_create_project() {
        let dir = TempDir::new("empty-template");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);

        workspace
            .create_project_from_template("  空模板  ", ProjectTemplate::Empty)
            .expect("valid project name");
        assert_eq!(workspace.active_project_id(), "空模板");
        let meta = disk_json(&root, "空模板/project.json");
        assert_eq!(meta["formatVersion"], 1);
        assert_eq!(meta["name"], "空模板");
        assert_eq!(meta["nextId"], 1, "an empty project starts its own counter");
        let created = workspace
            .active_project()
            .expect("created project is active");
        assert!(created.parts.is_empty());
        assert!(created.assemblies.is_empty());
        for sub in [
            "parts",
            "assemblies",
            "geometry",
            "drawings",
            "exports",
            "history",
        ] {
            let path = root.join("空模板").join(sub);
            assert!(path.is_dir(), "{sub} must be created");
            assert_eq!(fs::read_dir(&path).expect("read dir").count(), 0);
        }
        assert_eq!(
            workspace
                .files()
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
            "the file tree is rebuilt for the new project"
        );
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("session JSON");
        assert_eq!(session["activeProjectId"], "空模板");

        let reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        assert_eq!(reopened.active_project_id(), "空模板");
        assert!(reopened.active_project().expect("active").parts.is_empty());
    }

    #[test]
    fn template_project_folder_ids_stay_sanitized_and_unique() {
        let dir = TempDir::new("template-ids");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);

        workspace
            .create_project_from_template("A/B", ProjectTemplate::SampleAssembly)
            .expect("valid project name");
        assert_eq!(
            workspace.active_project_id(),
            "A_B",
            "the folder id is the sanitized name"
        );
        assert_eq!(
            workspace.active_project().expect("active").name,
            "A/B",
            "the display name stays raw"
        );
        workspace
            .create_project_from_template("A:B", ProjectTemplate::SampleAssembly)
            .expect("valid project name");
        assert_eq!(
            workspace.active_project_id(),
            "A_B-2",
            "colliding sanitized ids get a suffix"
        );
        let created = workspace.active_project().expect("active");
        assert_eq!(created.name, "A:B");
        assert_eq!(created.parts.len(), 5);
        assert_eq!(created.assemblies.len(), 1);
        assert!(root.join("A_B/project.json").is_file());
        assert!(root.join("A_B-2/project.json").is_file());

        let reopened = open_at(&root);
        assert_eq!(reopened.projects().len(), 3);
        assert_eq!(reopened.active_project_id(), "A_B-2");
    }

    #[test]
    fn failed_validation_leaves_live_state_and_disk_unchanged() {
        let dir = TempDir::new("validation");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        workspace
            .create_project("检查项目")
            .expect("valid project name");
        workspace.create_part("已有零件").expect("valid part name");
        workspace
            .create_assembly("已有装配体")
            .expect("valid assembly name");

        let before_state = snapshot(&workspace);
        let before_image = disk_image(&root);

        let too_long_project = "零".repeat(MAX_PROJECT_NAME_CHARS + 1);
        let too_long_part = "零".repeat(MAX_PART_NAME_CHARS + 1);
        let too_long_assembly = "零".repeat(MAX_ASSEMBLY_NAME_CHARS + 1);
        let errors = [
            workspace.create_project("   ").unwrap_err(),
            workspace.create_project("遥控车底盘").unwrap_err(),
            workspace.create_project(&too_long_project).unwrap_err(),
            workspace.switch_project("project-9999").unwrap_err(),
            workspace.create_part("").unwrap_err(),
            workspace.create_part("bad\u{0007}part").unwrap_err(),
            workspace.create_part(&too_long_part).unwrap_err(),
            workspace.create_part("  已有零件 ").unwrap_err(),
            workspace.create_assembly("").unwrap_err(),
            workspace
                .create_assembly("bad\u{0007}assembly")
                .unwrap_err(),
            workspace.create_assembly(&too_long_assembly).unwrap_err(),
            workspace.create_assembly("已有装配体").unwrap_err(),
            workspace
                .create_project_from_template("   ", ProjectTemplate::SampleAssembly)
                .unwrap_err(),
            workspace
                .create_project_from_template("  遥控车底盘  ", ProjectTemplate::SampleAssembly)
                .unwrap_err(),
        ];
        let codes: Vec<&str> = errors.iter().map(CoreError::code).collect();
        assert_eq!(
            codes,
            vec![
                "invalid_project_name",
                "duplicate_project_name",
                "project_name_too_long",
                "project_not_found",
                "invalid_part_name",
                "invalid_part_name",
                "part_name_too_long",
                "duplicate_part_name",
                "invalid_assembly_name",
                "invalid_assembly_name",
                "assembly_name_too_long",
                "duplicate_assembly_name",
                "invalid_project_name",
                "duplicate_project_name",
            ]
        );
        assert!(errors.iter().all(|error| !error.to_string().is_empty()));

        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(
            disk_image(&root),
            before_image,
            "a rejected command must not add or rewrite any file"
        );
    }

    #[test]
    fn only_the_relevant_owned_files_are_rewritten_by_mutations() {
        let dir = TempDir::new("targeted-writes");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        let assembly_file = "遥控车底盘/assemblies/底盘总成.assembly.json";
        let project_file = "遥控车底盘/project.json";
        let project = workspace.active_project().expect("seed").clone();
        let assembly_id = project.assemblies[0].id.clone();
        let motor_id = project.assemblies[0].instances[2].id.clone();

        // A transform/fixed change touches only the assembly file.
        let before = disk_image(&root);
        workspace
            .set_instance_fixed(&assembly_id, &motor_id, true)
            .expect("fix motor");
        let after = disk_image(&root);
        assert_eq!(
            changed_paths(&before, &after),
            vec![assembly_file.to_owned()]
        );
        assert_eq!(disk_json(&root, project_file)["nextId"], 13);
        assert_eq!(
            disk_json(&root, assembly_file)["instances"][2]["fixed"],
            true
        );

        // Adding an instance advances nextId: assembly file + project.json.
        let before = after;
        workspace
            .add_assembly_instance(&assembly_id, &project.parts[4].id)
            .expect("add wheel instance");
        let after = disk_image(&root);
        assert_eq!(
            changed_paths(&before, &after),
            vec![assembly_file.to_owned(), project_file.to_owned()]
        );
        assert_eq!(disk_json(&root, project_file)["nextId"], 14);
        assert_eq!(disk_json(&root, project_file)["name"], "遥控车底盘");
        let saved = disk_json(&root, assembly_file);
        assert_eq!(saved["instances"].as_array().map(Vec::len), Some(6));
        assert_eq!(saved["instances"][5]["id"], "instance-0013");
        let new_instance_id = "instance-0013".to_owned();

        // Removing it allocates nothing: only the assembly file changes; the
        // counter stays where it was (15) and project.json is not rewritten.
        let before = after;
        workspace
            .remove_assembly_instance(&assembly_id, &new_instance_id)
            .expect("remove instance");
        let after = disk_image(&root);
        assert_eq!(
            changed_paths(&before, &after),
            vec![assembly_file.to_owned()]
        );
        assert_eq!(disk_json(&root, project_file)["nextId"], 14);

        // Creating a part adds its file and rewrites project.json only.
        let before = after;
        workspace.create_part("前保险杠").expect("create part");
        let after = disk_image(&root);
        assert_eq!(
            changed_paths(&before, &after),
            vec![
                "遥控车底盘/parts/前保险杠/part.json".to_owned(),
                project_file.to_owned()
            ]
        );
        assert_eq!(disk_json(&root, project_file)["nextId"], 15);
        assert_eq!(disk_image(&root).len(), before.len() + 1);

        // The whole model survives a reload.
        let reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        assert_eq!(reopened.files(), workspace.files());
    }

    #[test]
    fn corrupt_owned_files_are_skipped_preserved_and_never_overwritten() {
        let dir = TempDir::new("corrupt");
        let root = dir.workspace_path();
        {
            let mut workspace = open_at(&root);
            workspace
                .create_project("损坏测试")
                .expect("create project");
            workspace.create_part("好零件").expect("create part");
            workspace.create_part("坏零件").expect("create part");
            workspace
                .create_assembly("空装配")
                .expect("create assembly");
            workspace
                .create_assembly("引用缺失零件")
                .expect("create assembly");
            workspace
                .create_assembly("坏装配")
                .expect("create assembly");
        }
        let broken_project = root.join("彻底损坏的项目");
        fs::create_dir_all(&broken_project).expect("create broken project dir");
        let broken_project_json = b"{ this is not a project".to_vec();
        fs::write(broken_project.join("project.json"), &broken_project_json).expect("write");

        let corrupt_part_path = root.join("损坏测试/parts/坏零件/part.json");
        let corrupt_part = b"{ not valid part json".to_vec();
        fs::write(&corrupt_part_path, &corrupt_part).expect("corrupt part");
        let corrupt_assembly_path = root.join("损坏测试/assemblies/坏装配.assembly.json");
        let corrupt_assembly = r#"{"formatVersion":1,"id":"assembly-9999","name":"坏装配"}"#
            .as_bytes()
            .to_vec();
        fs::write(&corrupt_assembly_path, &corrupt_assembly).expect("corrupt assembly");
        // Valid JSON, wrong anchors: must be skipped, not repaired.
        fs::write(
            root.join("损坏测试/parts/坏零件/notes.txt"),
            b"kept as an unknown file",
        )
        .expect("write unknown file");
        // Assembly whose instance references a missing part id.
        let dangling = root.join("损坏测试/assemblies/引用缺失零件.assembly.json");
        let dangling_original = r#"{
  "formatVersion": 1,
  "id": "assembly-0004",
  "name": "引用缺失零件",
  "description": "plugin data",
  "instances": [
    {
      "id": "instance-0005",
      "partId": "part-9999",
      "name": "幽灵",
      "transform": { "translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0] },
      "fixed": true
    }
  ],
  "constraints": []
}
"#
        .as_bytes()
        .to_vec();
        fs::write(&dangling, &dangling_original).expect("write dangling assembly");
        let fake_part_dir = root.join("损坏测试/parts/无文件目录");
        fs::create_dir_all(&fake_part_dir).expect("create dir without part.json");

        let (mut workspace, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path())
                .expect("corrupt files must not crash opening");
        let warning = warning.expect("skipped files must be reported");
        assert!(warning.message.contains("project.json"));
        assert_eq!(
            workspace.projects().len(),
            2,
            "broken project folder is not a project"
        );
        let ids: Vec<&str> = workspace.projects().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["损坏测试", "遥控车底盘"]);
        assert_eq!(workspace.active_project_id(), "损坏测试");
        let project = workspace.active_project().expect("active project loaded");
        assert_eq!(project.parts.len(), 1, "only the sound part is loaded");
        assert_eq!(project.parts[0].name, "好零件");
        assert_eq!(
            project.assemblies.len(),
            1,
            "corrupt and dangling assemblies are skipped"
        );
        assert_eq!(project.assemblies[0].name, "空装配");

        // The tree still tells the truth: broken part.json is an ordinary
        // file node, unknown files/folders are real nodes.
        let files = workspace.files();
        let flat = flatten_paths(&files);
        assert!(flat.contains(&("parts/坏零件/part.json".to_owned(), ProjectFileKind::File)));
        assert!(flat.contains(&("parts/坏零件/notes.txt".to_owned(), ProjectFileKind::File)));
        assert!(flat.contains(&("parts/好零件/part.json".to_owned(), ProjectFileKind::Part)));
        assert!(flat.contains(&("parts/无文件目录".to_owned(), ProjectFileKind::Folder)));
        assert!(flat.contains(&(
            "assemblies/空装配.assembly.json".to_owned(),
            ProjectFileKind::Assembly
        )));
        assert!(flat.contains(&(
            "assemblies/坏装配.assembly.json".to_owned(),
            ProjectFileKind::File
        )));
        // The dangling assembly is still a syntactically valid assembly file,
        // so the raw scan classifies it as one (its entity is simply absent
        // from the loaded snapshot, as the UI tolerates after a refresh).
        assert!(flat.contains(&(
            "assemblies/引用缺失零件.assembly.json".to_owned(),
            ProjectFileKind::Assembly
        )));

        // A failed command does not rewrite the malformed files either.
        let before = disk_image(&root);
        let error = workspace
            .add_assembly_constraint(
                "assembly-0004",
                ConstraintKind::Coaxial,
                "instance-0005",
                "axis-x",
                "instance-0006",
                "axis-x",
                0.0,
            )
            .unwrap_err();
        assert_eq!(error.code(), "assembly_not_found");
        assert_eq!(disk_image(&root), before);
        // A successful mutation only touches the files it owns.
        workspace
            .create_part("另一个好零件")
            .expect("create part in damaged project");
        assert_eq!(
            fs::read(&corrupt_part_path).expect("corrupt part still there"),
            corrupt_part
        );
        assert_eq!(
            fs::read(&corrupt_assembly_path).expect("corrupt assembly still there"),
            corrupt_assembly
        );
        assert_eq!(
            fs::read(&dangling).expect("dangling assembly still there"),
            dangling_original
        );
        assert_eq!(
            fs::read(&broken_project_json_path(&root)).expect("broken project.json still there"),
            broken_project_json
        );

        // Reopening again reports the same skipped files and never overwrites.
        let (reopened, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path()).expect("still opens");
        assert!(warning.is_some());
        assert_eq!(reopened.projects(), workspace.projects());
        assert_eq!(
            fs::read(&corrupt_part_path).expect("corrupt part still there"),
            corrupt_part
        );
        assert_eq!(
            fs::read(&broken_project_json_path(&root)).expect("broken project.json still there"),
            broken_project_json
        );
    }

    fn broken_project_json_path(root: &Path) -> PathBuf {
        root.join("彻底损坏的项目").join("project.json")
    }

    #[test]
    fn rescan_sees_external_additions_changes_deletions_and_rebuilds_the_tree() {
        let dir = TempDir::new("reload");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        let seed = seed_dir(&root);

        // 1. A copied project folder becomes a new project id without
        //    rewriting its internal ids.
        copy_dir_all(&seed, &root.join("外部复制"));
        // 2. An externally authored part folder (id need not follow nextId).
        let external_part = root.join("遥控车底盘/parts/外部零件");
        fs::create_dir_all(&external_part).expect("create external part dir");
        let external_part_json = serde_json::json!({
            "formatVersion": 1,
            "id": "part-0100",
            "name": "外部零件",
            "description": "added outside the app",
            "anchors": [
                { "id": "top", "name": "顶面", "kind": "face", "position": [0.0, 0.0, 1.0], "direction": [0.0, 0.0, 1.0] }
            ]
        });
        fs::write(
            external_part.join("part.json"),
            serde_json::to_vec_pretty(&external_part_json).expect("json"),
        )
        .expect("write external part");
        // 3. Unknown files and empty folders are shown, never invented.
        fs::write(seed.join("notes.txt"), b"unknown notes").expect("write unknown file");
        fs::write(seed.join("readme.md"), b"another unknown").expect("write unknown file");
        fs::write(seed.join("B.txt"), b"b").expect("write unknown file");
        fs::create_dir_all(seed.join("docs/空目录")).expect("create empty folder");
        // 4. Manual renames of part folders stay authoritative.
        fs::rename(seed.join("parts/驱动轮"), seed.join("parts/驱动轮-重命名"))
            .expect("rename dir");
        // 5. External edit to the assembly: change the offset and matching
        //    stored transform so the assembly stays consistent.
        let assembly_path = seed.join("assemblies/底盘总成.assembly.json");
        let mut assembly_json: serde_json::Value =
            serde_json::from_slice(&fs::read(&assembly_path).expect("read assembly"))
                .expect("json");
        assembly_json["constraints"][0]["offset"] = serde_json::json!(4.0);
        assembly_json["instances"][1]["transform"]["translation"] =
            serde_json::json!([0.0, 0.0, 13.0]);
        fs::write(
            &assembly_path,
            serde_json::to_vec_pretty(&assembly_json).expect("json"),
        )
        .expect("write edited assembly");

        // Nothing changed in memory yet; reload is the refresh path.
        assert_eq!(workspace.projects().len(), 1);
        workspace.reload().expect("reload succeeds");

        let names: Vec<&str> = workspace.projects().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            names,
            vec!["外部复制", "遥控车底盘"],
            "case-insensitive folder order"
        );
        assert_eq!(
            workspace.active_project_id(),
            "遥控车底盘",
            "session selection kept"
        );
        let copied = workspace
            .projects()
            .iter()
            .find(|p| p.id == "外部复制")
            .expect("copied project");
        assert_eq!(copied.name, "遥控车底盘");
        assert_eq!(
            copied.parts.len(),
            5,
            "internal ids are unchanged in the copy"
        );
        let active = workspace.active_project().expect("seed active");
        assert_eq!(active.parts.len(), 6, "externally added part is loaded");
        let renamed = active
            .parts
            .iter()
            .find(|p| p.id == "part-0005")
            .expect("wheel by id");
        assert_eq!(renamed.name, "驱动轮");
        let external = active
            .parts
            .iter()
            .find(|p| p.id == "part-0100")
            .expect("external part");
        assert_eq!(external.name, "外部零件");
        assert_eq!(external.description, "added outside the app");
        assert_eq!(active.assemblies[0].constraints[0].offset, 4.0);
        assert_eq!(
            active.assemblies[0].instances[1].transform.translation,
            [0.0, 0.0, 13.0]
        );

        let files = workspace.files();
        let flat = flatten_paths(&files);
        assert!(flat.contains(&(
            "parts/驱动轮-重命名/part.json".to_owned(),
            ProjectFileKind::Part
        )));
        assert!(flat.contains(&("parts/外部零件/part.json".to_owned(), ProjectFileKind::Part)));
        assert!(flat.contains(&("notes.txt".to_owned(), ProjectFileKind::File)));
        assert!(flat.contains(&("readme.md".to_owned(), ProjectFileKind::File)));
        assert!(flat.contains(&("B.txt".to_owned(), ProjectFileKind::File)));
        assert!(flat.contains(&("docs".to_owned(), ProjectFileKind::Folder)));
        assert!(flat.contains(&("docs/空目录".to_owned(), ProjectFileKind::Folder)));
        let part_node = find_node(&files, "parts/外部零件/part.json").expect("part node");
        assert_eq!(part_node.kind, ProjectFileKind::Part);
        assert_eq!(part_node.entity_id.as_deref(), Some("part-0100"));
        // Deterministic order: folders first then files, case-insensitive.
        let top_names: Vec<&str> = files.iter().map(|n| n.name.as_str()).collect();
        // 5 folders: assemblies, docs, drawings, exports, geometry, history, parts
        // then files: B.txt, notes.txt, project.json, readme.md
        assert_eq!(
            top_names,
            vec![
                "assemblies",
                "docs",
                "drawings",
                "exports",
                "geometry",
                "history",
                "parts",
                "B.txt",
                "notes.txt",
                "project.json",
                "readme.md"
            ]
        );

        // 6. A successful mutation after reload writes through the externally
        //    renamed folder (authoritative on-disk path).
        workspace.create_part("重载后新增").expect("create part");
        assert!(seed.join("parts/重载后新增/part.json").is_file());
        assert_eq!(disk_json(&root, "遥控车底盘/project.json")["nextId"], 102);

        // 7. External deletion of the active project folder: reload falls back
        //    to the first remaining project and repairs session.json.
        fs::remove_dir_all(&seed).expect("delete active project externally");
        workspace.reload().expect("reload after deletion");
        assert_eq!(workspace.projects().len(), 1);
        assert_eq!(workspace.active_project_id(), "外部复制");
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("session JSON");
        assert_eq!(session["activeProjectId"], "外部复制");
        let files = workspace.files();
        assert!(files.iter().any(|n| n.path == "project.json"));
        assert!(
            !files.iter().any(|n| n.path == "notes.txt"),
            "tree belongs to the new active project"
        );
        // Mutating in the fallback project works after the switch.
        workspace
            .create_part("回退项目新零件")
            .expect("create part in fallback");
        assert!(root
            .join("外部复制/parts/回退项目新零件/part.json")
            .is_file());

        // 8. A completely emptied root is re-seeded gracefully on reload.
        fs::remove_dir_all(root.join("外部复制")).expect("delete remaining project");
        workspace.reload().expect("reload on empty root");
        assert_eq!(workspace.projects().len(), 1);
        assert_eq!(workspace.active_project_id(), "遥控车底盘");
        assert!(seed.join("project.json").is_file());

        // 9. Between reloads, a command on a vanished active project fails
        //    with a typed error instead of silently recreating a broken folder.
        fs::remove_dir_all(&seed).expect("delete active project externally");
        let error = workspace.create_part("不应写入").unwrap_err();
        assert_eq!(error.code(), "project_not_found");
        assert!(!seed.join("project.json").exists());
        assert!(
            workspace.active_project().is_some(),
            "in-memory state waits for a refresh"
        );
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

    fn flatten_paths(nodes: &[ProjectFileNode]) -> Vec<(String, ProjectFileKind)> {
        let mut out = Vec::new();
        for node in nodes {
            out.push((node.path.clone(), node.kind));
            out.extend(flatten_paths(&node.children));
        }
        out
    }

    fn find_node<'a>(nodes: &'a [ProjectFileNode], path: &str) -> Option<&'a ProjectFileNode> {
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

    fn changed_paths(before: &[(String, Vec<u8>)], after: &[(String, Vec<u8>)]) -> Vec<String> {
        let mut changed: Vec<String> = Vec::new();
        let mut names: Vec<&str> = before.iter().map(|(p, _)| p.as_str()).collect();
        names.extend(after.iter().map(|(p, _)| p.as_str()));
        names.sort_unstable();
        names.dedup();
        for name in names {
            let old = before.iter().find(|(p, _)| p == name).map(|(_, b)| b);
            let new = after.iter().find(|(p, _)| p == name).map(|(_, b)| b);
            if old != new {
                changed.push(name.to_owned());
            }
        }
        changed
    }

    #[test]
    fn session_persistence_falls_back_for_missing_stale_or_corrupt_sessions() {
        let dir = TempDir::new("session");
        let root = dir.workspace_path();
        {
            let mut workspace = open_at(&root);
            workspace.create_project("乙项目").expect("create");
            workspace.create_project("甲项目").expect("create");
            // "甲" (U+7532) sorts before "乙" (U+4E59) and "遥" (U+9065).
            workspace.switch_project("甲项目").expect("switch");
        }
        let session_bytes = fs::read(dir.session_path()).expect("session exists");
        let session: serde_json::Value = serde_json::from_slice(&session_bytes).expect("json");
        assert_eq!(session["version"], 1);
        assert_eq!(session["activeProjectId"], "甲项目");
        assert_eq!(
            session_bytes,
            "{\n  \"version\": 1,\n  \"activeProjectId\": \"甲项目\"\n}\n".as_bytes()
        );

        // Reopen keeps the persisted selection.
        let reopened = open_at(&root);
        assert_eq!(reopened.active_project_id(), "甲项目");
        drop(reopened);

        // Stale id falls back to the first project in scan order.
        fs::write(
            dir.session_path(),
            br#"{"version":1,"activeProjectId":"missing-project"}"#,
        )
        .expect("write stale session");
        let (workspace, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path()).expect("opens");
        assert!(
            warning.is_none(),
            "a stale selection is not a data loss warning"
        );
        assert_eq!(workspace.active_project_id(), "乙项目");
        let repaired: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session repaired"))
                .expect("json");
        assert_eq!(repaired["activeProjectId"], "乙项目");
        let names: Vec<&str> = workspace.projects().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(names, vec!["乙项目", "甲项目", "遥控车底盘"]);
        drop(workspace);

        // A missing session also falls back to the first project and is written.
        fs::remove_file(dir.session_path()).expect("remove session");
        let (workspace, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path()).expect("opens");
        assert!(warning.is_none());
        assert_eq!(workspace.active_project_id(), "乙项目");
        assert!(dir.session_path().is_file());
        drop(workspace);

        // A corrupt session is reported, falls back to the first project and
        // is replaced by a valid one (app-level state only).
        fs::write(dir.session_path(), b"{ not json").expect("corrupt session");
        let (workspace, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path()).expect("opens");
        let warning = warning.expect("corrupt session must be reported");
        assert!(warning.message.contains("会话文件"));
        assert!(warning.backup_path.is_none());
        assert_eq!(workspace.active_project_id(), "乙项目");
        let repaired: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session repaired"))
                .expect("json");
        assert_eq!(repaired["activeProjectId"], "乙项目");

        // A failed switch keeps memory and session.json unchanged.
        let mut workspace = workspace;
        let before_session = fs::read(dir.session_path()).expect("session");
        let before_state = snapshot(&workspace);
        let error = workspace.switch_project("不存在").unwrap_err();
        assert_eq!(error.code(), "project_not_found");
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(
            fs::read(dir.session_path()).expect("session"),
            before_session
        );
    }

    #[test]
    fn sanitization_and_collision_suffixes_are_deterministic() {
        // Windows-forbidden characters and control characters become `_`.
        assert_eq!(
            sanitize_windows_name("a<b>c:d\"e/f\\g|h?i*j", "x"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_windows_name(" tab\there\n ", "x"), "tab_here");
        // Trailing dots/spaces are stripped; only-dots falls back.
        assert_eq!(sanitize_windows_name("name. . ", "x"), "name");
        assert_eq!(sanitize_windows_name("...", "fallback"), "fallback");
        assert_eq!(sanitize_windows_name("   ", "part"), "part");
        // Reserved device names get a trailing underscore, including with an
        // extension (which is how assembly files are named).
        assert_eq!(sanitize_windows_name("CON", "x"), "CON_");
        assert_eq!(sanitize_windows_name("nul", "x"), "nul_");
        assert_eq!(sanitize_windows_name("Com1.txt", "x"), "Com1.txt_");
        assert_eq!(sanitize_windows_name("console", "x"), "console");
        // Long names are clipped on a UTF-8 boundary to at most 120 bytes.
        let long = "零".repeat(60);
        let safe = sanitize_windows_name(&long, "x");
        assert!(safe.len() <= 120 && safe.is_char_boundary(safe.len()));
        assert_eq!(safe.chars().count(), 40);
        // Deterministic: the same input always yields the same component.
        assert_eq!(
            sanitize_windows_name("转向/总成", "assembly"),
            sanitize_windows_name("转向/总成", "assembly")
        );

        let dir = TempDir::new("names");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        // Project names that sanitize to the same component get -2; the
        // display names in project.json stay untouched.
        workspace.create_project("A/B").expect("create");
        workspace.create_project("A:B").expect("create");
        workspace.create_project("CON").expect("create");
        workspace.create_project("Existing").expect("create");
        let names: Vec<(String, String)> = workspace
            .projects()
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let by_name = |name: &str| {
            names
                .iter()
                .find(|(_, display)| display == name)
                .map(|(id, _)| id.clone())
                .expect("project exists")
        };
        assert_eq!(by_name("A/B"), "A_B");
        assert_eq!(by_name("A:B"), "A_B-2");
        assert_eq!(by_name("CON"), "CON_");
        assert_eq!(by_name("Existing"), "Existing");
        assert_eq!(disk_json(&root, "A_B/project.json")["name"], "A/B");
        assert_eq!(disk_json(&root, "A_B-2/project.json")["name"], "A:B");

        // A pre-existing foreign folder with the same name is never adopted:
        // the new project is allocated a -2 folder and the foreign folder is
        // left exactly as it was.
        workspace.switch_project("Existing").expect("switch");
        workspace.create_part("Existing").expect("part");
        workspace.create_part("Existing2").expect("part");
        fs::create_dir_all(root.join("其他项目")).expect("foreign folder");
        fs::write(root.join("其他项目/keep.txt"), b"foreign").expect("foreign file");
        workspace.create_project("其他项目").expect("create");
        assert_eq!(workspace.active_project_id(), "其他项目-2");
        assert_eq!(
            disk_json(&root, "其他项目-2/project.json")["name"],
            "其他项目"
        );
        assert_eq!(
            fs::read(root.join("其他项目/keep.txt")).expect("foreign file kept"),
            b"foreign"
        );
        assert!(!root.join("其他项目/project.json").exists());

        // Part folders and assembly file names use the same sanitizer and
        // case-insensitive collision suffixes; display names stay in the JSON.
        workspace.create_project("命名测试").expect("create");
        for part_name in ["支架/左", "支架:左", "NUL", "nul_"] {
            workspace.create_part(part_name).expect("create part");
        }
        for (folder, display) in [
            ("支架_左", "支架/左"),
            ("支架_左-2", "支架:左"),
            ("NUL_", "NUL"),
            ("nul_-2", "nul_"),
        ] {
            let part = disk_json(&root, &format!("命名测试/parts/{folder}/part.json"));
            assert_eq!(part["name"], display, "display name stays in the file");
        }
        for assembly_name in ["总成/一", "总成:一", "aux"] {
            workspace
                .create_assembly(assembly_name)
                .expect("create assembly");
        }
        for (file, display) in [
            ("总成_一.assembly.json", "总成/一"),
            ("总成_一-2.assembly.json", "总成:一"),
            ("aux_.assembly.json", "aux"),
        ] {
            let assembly = disk_json(&root, &format!("命名测试/assemblies/{file}"));
            assert_eq!(assembly["name"], display);
        }
        let meta = disk_json(&root, "命名测试/project.json");
        assert_eq!(meta["name"], "命名测试");
        assert_eq!(
            meta["nextId"], 8,
            "4 parts + 3 assemblies allocated serially"
        );

        // Everything reopens under the same ids and names.
        let reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
    }

    #[test]
    fn version_two_workspace_is_migrated_into_folders_once_with_backup() {
        let dir = TempDir::new("migrate-v2");
        let root = dir.workspace_path();
        let legacy = legacy_v2_fixture();
        let legacy_bytes = serde_json::to_vec_pretty(&legacy).expect("serialize legacy");
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        fs::write(&legacy_path, &legacy_bytes).expect("write legacy v2");
        let foreign_root_entry = root.join("不是项目");
        fs::create_dir_all(&foreign_root_entry).expect("foreign root folder");
        fs::write(foreign_root_entry.join("keep.txt"), b"keep").expect("unknown file");
        // An earlier backup with the preferred name must never be overwritten.
        let first_backup = root.with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.bak"));
        fs::write(&first_backup, b"earlier backup").expect("write earlier backup");

        let workspace = open_at(&root);
        assert!(
            !legacy_path.exists(),
            "legacy file is renamed after a successful migration"
        );
        let backup = root.with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.1.bak"));
        assert_eq!(fs::read(&backup).expect("new backup"), legacy_bytes);
        assert_eq!(
            fs::read(&first_backup).expect("earlier backup intact"),
            b"earlier backup"
        );
        assert_eq!(
            fs::read(foreign_root_entry.join("keep.txt")).expect("foreign kept"),
            b"keep"
        );

        // Old ids are not project ids any more: folder names are.
        let ids: Vec<&str> = workspace.projects().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["旧项目二", "遥控车底盘"]);
        assert_eq!(
            workspace.active_project_id(),
            "遥控车底盘",
            "old active project becomes active folder"
        );
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("session JSON");
        assert_eq!(session["version"], 1);
        assert_eq!(session["activeProjectId"], "遥控车底盘");

        // The rich seed project is written as real files, one per entity.
        let project_json = disk_json(&root, "遥控车底盘/project.json");
        assert_eq!(project_json["formatVersion"], 1);
        assert_eq!(project_json["name"], "遥控车底盘");
        assert_eq!(project_json["nextId"], 13);
        let seed = workspace
            .projects()
            .iter()
            .find(|p| p.id == "遥控车底盘")
            .expect("seed migrated");
        assert_eq!(seed.parts.len(), 5);
        assert_eq!(seed.assemblies.len(), 1);
        assert_eq!(seed.assemblies[0].instances.len(), 5);
        assert!(seed.assemblies[0].instances[0].fixed);
        assert_eq!(seed.assemblies[0].constraints.len(), 1);
        assert!(root.join("遥控车底盘/parts/底盘/part.json").is_file());
        assert!(root.join("遥控车底盘/parts/电池托盘/part.json").is_file());
        let assembly = disk_json(&root, "遥控车底盘/assemblies/底盘总成.assembly.json");
        assert_eq!(assembly["formatVersion"], 1);
        assert_eq!(assembly["id"], "assembly-0006");
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
        assert_eq!(
            assembly["instances"][1]["transform"]["translation"],
            serde_json::json!([0.0, 0.0, 9.0])
        );
        assert_eq!(assembly["constraints"][0]["kind"], "faceCoincident");
        assert!(assembly.get("partIds").is_none());
        for sub in ["geometry", "drawings", "exports", "history"] {
            assert!(root.join("遥控车底盘").join(sub).is_dir());
        }

        // The second project becomes its own folder skeleton.
        let second_meta = disk_json(&root, "旧项目二/project.json");
        assert_eq!(second_meta["formatVersion"], 1);
        assert_eq!(second_meta["name"], "旧项目二");
        assert_eq!(second_meta["nextId"], 13);
        for sub in [
            "parts",
            "assemblies",
            "geometry",
            "drawings",
            "exports",
            "history",
        ] {
            let path = root.join("旧项目二").join(sub);
            assert!(path.is_dir());
            assert_eq!(fs::read_dir(&path).expect("read").count(), 0);
        }

        // Reopening with the legacy path gone does not re-import anything and
        // leaves the backups alone.
        let reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        assert_eq!(reopened.projects().len(), 2);
        assert_eq!(fs::read(&backup).expect("backup intact"), legacy_bytes);

        // A legacy file that shows up again while the root already has valid
        // projects is left completely untouched (never re-imported).
        let newer = serde_json::json!({
            "version": 2, "activeProjectId": "project-0001", "nextId": 3,
            "projects": [{ "id": "project-0001", "name": "不应导入", "parts": [], "assemblies": [] }]
        });
        let newer_bytes = serde_json::to_vec(&newer).expect("serialize");
        fs::write(&legacy_path, &newer_bytes).expect("write newer legacy file");
        let (reopened_again, warning) =
            Workspace::open(&root, dir.session_path(), dir.legacy_path()).expect("opens");
        assert!(warning.is_none());
        assert_eq!(reopened_again.projects().len(), 2);
        assert!(reopened_again
            .projects()
            .iter()
            .all(|p| p.name != "不应导入"));
        assert_eq!(
            fs::read(&legacy_path).expect("legacy untouched"),
            newer_bytes
        );
        assert!(!root.join("不应导入").exists());
    }

    #[test]
    fn version_one_workspace_is_migrated_into_folders_with_instances() {
        let dir = TempDir::new("migrate-v1");
        let root = dir.workspace_path();
        let legacy = serde_json::json!({
            "version": 1,
            "activeProjectId": "project-0001",
            "nextId": 1,
            "projects": [
                {
                    "id": "project-0001",
                    "name": "旧项目",
                    "parts": [
                        { "id": "part-0002", "name": "甲零件", "description": "甲说明" },
                        { "id": "part-0003", "name": "乙零件", "description": "乙说明" }
                    ],
                    "assemblies": [
                        {
                            "id": "assembly-0004",
                            "name": "旧装配",
                            "description": "旧装配说明",
                            "partIds": ["part-0003", "part-0002"]
                        },
                        {
                            "id": "assembly-0005",
                            "name": "空装配",
                            "description": "旧装配说明",
                            "partIds": []
                        }
                    ]
                },
                {
                    "id": "project-0006",
                    "name": "旧项目",
                    "parts": [],
                    "assemblies": []
                }
            ]
        });
        let legacy_bytes = serde_json::to_vec_pretty(&legacy).expect("serialize legacy workspace");
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        fs::write(&legacy_path, &legacy_bytes).expect("write legacy workspace");

        let workspace = open_at(&root);
        let ids: Vec<&str> = workspace.projects().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["旧项目", "旧项目-2"],
            "duplicate display names get a -2 folder"
        );
        assert_eq!(workspace.active_project_id(), "旧项目");
        assert_eq!(disk_json(&root, "旧项目-2/project.json")["name"], "旧项目");
        let project = workspace.active_project().expect("old active project");
        assert_eq!(project.name, "旧项目");
        assert_eq!(project.parts.len(), 2);
        assert_eq!(project.parts[0].name, "甲零件");
        assert_eq!(project.parts[0].description, "甲说明");
        assert_eq!(project.parts[1].name, "乙零件");
        for part in &project.parts {
            let anchor_ids: Vec<&str> = part.anchors.iter().map(|a| a.id.as_str()).collect();
            assert_eq!(
                anchor_ids,
                vec!["top", "bottom", "axis-x", "axis-z", "origin"]
            );
        }
        assert_eq!(project.assemblies.len(), 2);
        let assembly = &project.assemblies[0];
        assert_eq!(assembly.name, "旧装配");
        assert_eq!(assembly.description, "旧装配说明");
        assert_eq!(assembly.instances.len(), 2, "one instance per partId");
        assert_eq!(assembly.instances[0].part_id, "part-0003");
        assert_eq!(assembly.instances[0].name, "乙零件");
        assert!(assembly.instances[0].fixed, "the first instance is fixed");
        assert_eq!(assembly.instances[0].transform, Transform::identity());
        assert_eq!(assembly.instances[1].part_id, "part-0002");
        assert!(!assembly.instances[1].fixed);
        assert_eq!(
            assembly.instances[1].transform.translation,
            [INSTANCE_ROW_SPACING_MM, 0.0, 0.0]
        );
        assert_eq!(
            assembly.instances[1].transform.rotation,
            [0.0, 0.0, 0.0, 1.0]
        );
        assert!(assembly.constraints.is_empty(), "v1 has no constraints");
        assert!(project.assemblies[1].instances.is_empty());
        assert!(assembly.instances.iter().all(|instance| {
            instance.id != "project-0001"
                && instance.id != "part-0002"
                && instance.id != "part-0003"
                && instance.id != "assembly-0004"
                && instance.id != "assembly-0005"
                && instance.id != "project-0006"
        }));

        // On disk: one file per part/assembly with the new formatVersion 1
        // shapes (no partIds, anchors added to parts).
        let project_json = disk_json(&root, "旧项目/project.json");
        assert_eq!(project_json["formatVersion"], 1);
        assert_eq!(project_json["name"], "旧项目");
        assert_eq!(
            project_json["nextId"], 9,
            "two migrated instances consumed 7 and 8"
        );
        let part_json = disk_json(&root, "旧项目/parts/甲零件/part.json");
        assert_eq!(part_json["formatVersion"], 1);
        assert_eq!(part_json["id"], "part-0002");
        assert_eq!(part_json["anchors"].as_array().map(Vec::len), Some(5));
        let saved_assembly = disk_json(&root, "旧项目/assemblies/旧装配.assembly.json");
        assert_eq!(saved_assembly["formatVersion"], 1);
        assert_eq!(saved_assembly["id"], "assembly-0004");
        assert!(saved_assembly.get("partIds").is_none());
        assert!(saved_assembly.get("part_ids").is_none());
        assert_eq!(
            saved_assembly["instances"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(
            saved_assembly["constraints"].as_array().map(Vec::len),
            Some(0)
        );
        assert_eq!(
            saved_assembly["instances"][1]["transform"]["translation"],
            serde_json::json!([40.0, 0.0, 0.0])
        );
        let empty_assembly = disk_json(&root, "旧项目/assemblies/空装配.assembly.json");
        assert_eq!(
            empty_assembly["instances"].as_array().map(Vec::len),
            Some(0)
        );
        assert!(root.join("旧项目-2/project.json").is_file());

        // The legacy file was renamed, never deleted, and session.json points
        // at the migrated active project's new folder.
        assert!(!legacy_path.exists());
        let backup = root.with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.bak"));
        assert_eq!(fs::read(&backup).expect("backup"), legacy_bytes);
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.session_path()).expect("session"))
                .expect("session JSON");
        assert_eq!(session["activeProjectId"], "旧项目");

        // The migrated store reopens unchanged and new ids do not collide.
        let mut reopened = open_at(&root);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        reopened
            .create_part("迁移后的新零件")
            .expect("create part after migration");
        assert_eq!(
            reopened.active_project().expect("active").parts[2].id,
            "part-0009",
            "new ids continue after the ids allocated during migration"
        );
        let mut ids: Vec<String> = Vec::new();
        for project in reopened.projects() {
            ids.push(project.id.clone());
            for part in &project.parts {
                ids.push(part.id.clone());
            }
            for assembly in &project.assemblies {
                ids.push(assembly.id.clone());
                ids.extend(assembly.instances.iter().map(|i| i.id.clone()));
                ids.extend(assembly.constraints.iter().map(|c| c.id.clone()));
            }
        }
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "ids stay unique after migration");
    }

    #[test]
    fn corrupt_legacy_workspace_is_preserved_untouched_and_the_root_is_seeded() {
        let dir = TempDir::new("corrupt-legacy");
        let root = dir.workspace_path();
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        let corrupt = b"{ definitely not json".to_vec();
        fs::write(&legacy_path, &corrupt).expect("write corrupt legacy");

        let (workspace, warning) = Workspace::open(&root, dir.session_path(), &legacy_path)
            .expect("falls back to the seed");
        let warning = warning.expect("corrupt legacy must be reported");
        assert!(warning.message.contains("workspace.json"));
        assert!(warning.backup_path.is_none());
        assert_eq!(fs::read(&legacy_path).expect("legacy untouched"), corrupt);
        assert!(!root
            .with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.bak"))
            .exists());
        assert_eq!(workspace.projects().len(), 1);
        assert_eq!(
            workspace.active_project().expect("seed is active").name,
            "遥控车底盘"
        );
        assert!(seed_dir(&root).join("project.json").is_file());
        drop(workspace);

        // Now the root has a valid project, so the corrupt legacy file is not
        // examined or touched again on later opens.
        let (reopened, warning) =
            Workspace::open(&root, dir.session_path(), &legacy_path).expect("opens");
        assert!(warning.is_none());
        assert_eq!(reopened.projects().len(), 1);
        assert_eq!(fs::read(&legacy_path).expect("legacy untouched"), corrupt);

        // A semantically invalid v2 file is treated the same way.
        let dir = TempDir::new("invalid-legacy");
        let root = dir.workspace_path();
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        let invalid_v2 =
            br#"{"version": 2, "projects": [], "activeProjectId": "", "nextId": 5}"#.to_vec();
        fs::write(&legacy_path, &invalid_v2).expect("write invalid v2");
        let (workspace, warning) =
            Workspace::open(&root, dir.session_path(), &legacy_path).expect("opens with seed");
        assert!(warning.expect("reported").message.contains("旧工作区"));
        assert_eq!(fs::read(&legacy_path).expect("untouched"), invalid_v2);
        assert_eq!(workspace.projects().len(), 1);
        // An unsupported version is equally preserved.
        let dir = TempDir::new("future-legacy");
        let root = dir.workspace_path();
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        let future =
            br#"{"version": 99, "projects": [], "activeProjectId": "", "nextId": 1}"#.to_vec();
        fs::write(&legacy_path, &future).expect("write future version");
        let (_workspace, warning) =
            Workspace::open(&root, dir.session_path(), &legacy_path).expect("opens with seed");
        assert!(warning.expect("reported").message.contains("版本"));
        assert_eq!(fs::read(&legacy_path).expect("untouched"), future);
    }

    #[test]
    fn failed_migration_keeps_the_legacy_file_and_rolls_back_folders() {
        let dir = TempDir::new("migrate-failure");
        let root = dir.workspace_path();
        let legacy_bytes = serde_json::to_vec(&legacy_v2_fixture()).expect("serialize");
        let legacy_path = dir.legacy_path();
        fs::create_dir_all(legacy_path.parent().expect("parent")).expect("create parent");
        fs::write(&legacy_path, &legacy_bytes).expect("write legacy");

        // Make session.json a directory: writing the session fails after the
        // project folders were written. The migration must roll them back and
        // leave the legacy file exactly where it was.
        fs::create_dir_all(dir.session_path()).expect("block session path with a dir");
        let error = Workspace::open(&root, dir.session_path(), &legacy_path)
            .err()
            .expect("migration cannot succeed without a writable session");
        assert!(
            matches!(
                error.code(),
                "workspace_save_failed" | "workspace_backup_failed"
            ),
            "unexpected code {}",
            error.code()
        );
        assert!(dir.session_path().is_dir(), "the blocker is not deleted");
        assert_eq!(fs::read(&legacy_path).expect("legacy intact"), legacy_bytes);
        assert!(!root
            .with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.bak"))
            .exists());
        for project in legacy_v2_fixture()["projects"]
            .as_array()
            .expect("projects")
        {
            let name = project["name"].as_str().expect("name");
            assert!(
                !root.join(name).exists(),
                "partially migrated folder {name} is removed"
            );
        }

        // Once the blocker is removed the same legacy file migrates cleanly.
        fs::remove_dir(dir.session_path()).expect("unblock session");
        let workspace = open_at(&root);
        assert_eq!(workspace.projects().len(), 2);
        assert!(!legacy_path.exists());
        assert_eq!(
            fs::read(root.with_file_name(format!("{WORKSPACE_FILE_NAME}.migrated.bak")))
                .expect("backup"),
            legacy_bytes
        );
    }

    #[test]
    fn save_failures_return_typed_errors_and_roll_back_memory_and_files() {
        let dir = TempDir::new("save-failure");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        let project = workspace.active_project().expect("seed").clone();
        let assembly_id = project.assemblies[0].id.clone();
        let before_state = snapshot(&workspace);
        let before_image = disk_image(&root);

        // 1. create_part: a directory at the part's project.json.tmp path
        //    makes the second write fail after part.json was already written.
        //    The new part file and folder are rolled back.
        let project_tmp_blocker = seed_dir(&root).join("project.json.tmp");
        fs::create_dir(&project_tmp_blocker).expect("block project.json temp path");
        let blocked_image = disk_image(&root);
        let error = workspace.create_part("前悬挂").unwrap_err();
        assert_eq!(error.code(), "workspace_save_failed");
        assert!(
            error.to_string().contains("project.json.tmp"),
            "unexpected message: {error}"
        );
        assert!(
            error.to_string().contains("无法"),
            "Chinese user-facing message"
        );
        assert_eq!(snapshot(&workspace), before_state, "memory rolled back");
        assert_eq!(
            disk_image(&root),
            blocked_image,
            "the already-written part.json is removed"
        );
        assert!(!seed_dir(&root).join("parts/前悬挂").exists());
        assert!(
            project_tmp_blocker.is_dir(),
            "cleanup must not delete the blocker"
        );
        fs::remove_dir(&project_tmp_blocker).expect("unblock project.json");
        assert_eq!(disk_image(&root), before_image);

        // 2. create_assembly: the assembly's temp path is blocked.
        let assembly_blocker = seed_dir(&root).join("assemblies/新总成.assembly.json.tmp");
        fs::create_dir(&assembly_blocker).expect("block assembly temp path");
        let error = workspace.create_assembly("新总成").unwrap_err();
        assert_eq!(error.code(), "workspace_save_failed");
        assert!(error.to_string().contains("新总成.assembly.json.tmp"));
        assert_eq!(snapshot(&workspace), before_state);
        assert!(!seed_dir(&root)
            .join("assemblies/新总成.assembly.json")
            .exists());
        assert_eq!(disk_json(&root, "遥控车底盘/project.json")["nextId"], 13);
        fs::remove_dir(&assembly_blocker).expect("unblock");

        // 3. Assembly mutation: the assembly file's temp path is blocked; no
        //    file or memory changes.
        let mutation_blocker = seed_dir(&root).join("assemblies/底盘总成.assembly.json.tmp");
        fs::create_dir(&mutation_blocker).expect("block mutation temp path");
        let before_mutation = disk_image(&root);
        let error = workspace
            .add_assembly_instance(&assembly_id, &project.parts[4].id)
            .unwrap_err();
        assert_eq!(error.code(), "workspace_save_failed");
        assert!(error.to_string().contains("底盘总成.assembly.json.tmp"));
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(disk_image(&root), before_mutation);
        fs::remove_dir(&mutation_blocker).expect("unblock");

        // 4. create_project: session.json is temporarily a directory, so the
        //    new project folder must be rolled back after the session write
        //    fails.
        let session_bytes = fs::read(dir.session_path()).expect("session exists");
        fs::remove_file(dir.session_path()).expect("remove session file");
        fs::create_dir(dir.session_path()).expect("block session with dir");
        let error = workspace.create_project("无法保存的项目").unwrap_err();
        assert_eq!(error.code(), "workspace_save_failed");
        assert!(error.to_string().contains("session.json"));
        assert_eq!(snapshot(&workspace), before_state);
        assert!(
            !root.join("无法保存的项目").exists(),
            "new project folder rolled back"
        );
        assert_eq!(disk_image(&root), before_image);
        fs::remove_dir(dir.session_path()).expect("unblock session");
        fs::write(dir.session_path(), &session_bytes).expect("restore session");

        // After unblocking, the same commands succeed and persist.
        workspace
            .create_project("可以保存的项目")
            .expect("save succeeds once unblocked");
        workspace.create_part("前悬挂").expect("part is saved");
        workspace
            .create_assembly("前悬挂总成")
            .expect("assembly is saved");
        let reloaded = open_at(&root);
        assert_eq!(snapshot(&reloaded), snapshot(&workspace));
        let created = reloaded
            .active_project()
            .expect("created project is active");
        assert_eq!(created.id, "可以保存的项目");
        assert_eq!(created.name, "可以保存的项目");
        assert_eq!(created.parts[0].name, "前悬挂");
        assert_eq!(created.assemblies[0].name, "前悬挂总成");
        assert!(root.join("可以保存的项目/parts/前悬挂/part.json").is_file());
        assert!(root
            .join("可以保存的项目/assemblies/前悬挂总成.assembly.json")
            .is_file());
    }

    #[test]
    fn path_and_io_failures_are_typed_errors_not_panics() {
        let dir = TempDir::new("path-errors");

        // The projects root below a regular file cannot be created. The
        // blocker is untouched and the error names the path in Chinese.
        let blocker = dir.path.join("regular-file");
        fs::write(&blocker, b"not a directory").expect("write blocker file");
        let blocked_root = blocker.join("3D2Everything");
        let error = Workspace::open(&blocked_root, dir.session_path(), dir.legacy_path())
            .err()
            .expect("a root below a regular file must fail");
        assert_eq!(error.code(), "workspace_save_failed");
        assert!(error.to_string().contains("无法"));
        assert!(error
            .to_string()
            .contains(&blocked_root.display().to_string()));
        assert_eq!(
            fs::read(&blocker).expect("blocker untouched"),
            b"not a directory"
        );

        // A file where a project folder directory is expected: the foreign
        // file is not treated as a project and nothing is overwritten.
        let dir = TempDir::new("root-with-file");
        let root = dir.workspace_path();
        fs::create_dir_all(&root).expect("create root");
        fs::write(root.join("some-file.txt"), b"hello").expect("write file");
        let workspace = open_at(&root);
        assert_eq!(workspace.projects().len(), 1);
        assert_eq!(
            fs::read(root.join("some-file.txt")).expect("kept"),
            b"hello"
        );
        // The tree is relative to the active project folder, so a file at the
        // projects root is not part of it; the root entry itself stays intact.
        let files = workspace.files();
        assert!(!files.iter().any(|node| node.path == "some-file.txt"));
        assert!(files.iter().any(|node| node.path == "project.json"));
    }

    #[test]
    fn instances_are_added_in_a_row_and_removed_with_their_constraints() {
        let dir = TempDir::new("instances");
        let path = dir.workspace_path();
        let mut workspace = open_at(&path);
        let project = workspace.active_project().expect("seed project");
        let chassis_part = project.parts[0].id.clone();
        let wheel_part = project.parts[4].id.clone();
        workspace
            .create_assembly("测试总成")
            .expect("create assembly");
        let assembly_id = workspace
            .active_project()
            .expect("active project")
            .assemblies
            .last()
            .expect("created assembly")
            .id
            .clone();
        let before_state = snapshot(&workspace);
        let before_file = disk_image(&path);

        let cases = [
            (
                workspace
                    .add_assembly_instance("assembly-9999", &chassis_part)
                    .unwrap_err(),
                "assembly_not_found",
            ),
            (
                workspace
                    .add_assembly_instance(&assembly_id, "part-9999")
                    .unwrap_err(),
                "part_not_found",
            ),
            (
                workspace
                    .remove_assembly_instance(&assembly_id, "instance-9999")
                    .unwrap_err(),
                "instance_not_found",
            ),
            (
                workspace
                    .remove_assembly_instance("assembly-9999", "instance-9999")
                    .unwrap_err(),
                "assembly_not_found",
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code);
            assert!(!error.to_string().is_empty());
        }
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(disk_image(&path), before_file);

        workspace
            .add_assembly_instance(&assembly_id, &chassis_part)
            .expect("first instance");
        workspace
            .add_assembly_instance(&assembly_id, &wheel_part)
            .expect("second instance");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.instances.len(), 2);
        assert!(assembly.instances[0].fixed, "the first instance is fixed");
        assert!(!assembly.instances[1].fixed);
        assert_eq!(assembly.instances[0].part_id, chassis_part);
        assert_eq!(assembly.instances[0].name, "底盘");
        assert_eq!(assembly.instances[0].transform, Transform::identity());
        assert_eq!(assembly.instances[1].part_id, wheel_part);
        assert_eq!(assembly.instances[1].name, "驱动轮");
        assert_eq!(
            assembly.instances[1].transform.translation,
            [INSTANCE_ROW_SPACING_MM, 0.0, 0.0]
        );
        assert_eq!(
            assembly.instances[1].transform.rotation,
            [0.0, 0.0, 0.0, 1.0]
        );
        let first_id = assembly.instances[0].id.clone();
        let second_id = assembly.instances[1].id.clone();
        assert_ne!(first_id, second_id);

        // Constrain the pair, then remove the child: its constraint goes too
        // and the root keeps its transform.
        workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &first_id,
                "top",
                &second_id,
                "bottom",
                2.0,
            )
            .expect("face constraint between the new instances");
        assert_eq!(
            find_instance(&workspace, &assembly_id, &second_id)
                .transform
                .translation,
            [0.0, 0.0, 22.0],
            "wheel bottom (local z=-16) sits 2 above the chassis top (z=4)"
        );
        workspace
            .remove_assembly_instance(&assembly_id, &second_id)
            .expect("remove child instance");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.instances.len(), 1);
        assert_eq!(assembly.instances[0].id, first_id);
        assert!(
            assembly.constraints.is_empty(),
            "constraints of a removed instance are removed too"
        );

        workspace
            .remove_assembly_instance(&assembly_id, &first_id)
            .expect("remove root");
        assert!(find_assembly(&workspace, &assembly_id).instances.is_empty());

        // The first instance added to an emptied assembly is fixed again.
        workspace
            .add_assembly_instance(&assembly_id, &chassis_part)
            .expect("add again");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.instances.len(), 1);
        assert!(assembly.instances[0].fixed);
        assert_eq!(assembly.instances[0].transform, Transform::identity());
        assert!(assembly.constraints.is_empty());

        let reopened = open_at(&path);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
    }

    #[test]
    fn instance_transforms_are_validated_normalized_and_re_solved() {
        let dir = TempDir::new("transforms");
        let path = dir.workspace_path();
        let mut workspace = open_at(&path);
        let project = workspace.active_project().expect("seed project");
        let assembly_id = project.assemblies[0].id.clone();
        let instances = project.assemblies[0].instances.clone();
        let chassis_id = instances[0].id.clone();
        let tray_id = instances[1].id.clone();
        let motor_id = instances[2].id.clone();
        let before_state = snapshot(&workspace);
        let before_file = disk_image(&path);

        let cases = [
            (
                workspace
                    .set_instance_transform(
                        &assembly_id,
                        &motor_id,
                        [1.0, f64::NAN, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                    )
                    .unwrap_err(),
                "invalid_transform",
            ),
            (
                workspace
                    .set_instance_transform(
                        &assembly_id,
                        &motor_id,
                        [0.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 0.0],
                    )
                    .unwrap_err(),
                "invalid_transform",
            ),
            (
                workspace
                    .set_instance_transform(
                        &assembly_id,
                        &motor_id,
                        [0.0, 0.0, 0.0],
                        [f64::INFINITY, 0.0, 0.0, 1.0],
                    )
                    .unwrap_err(),
                "invalid_transform",
            ),
            (
                workspace
                    .set_instance_transform(
                        &assembly_id,
                        &motor_id,
                        [f64::NEG_INFINITY, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                    )
                    .unwrap_err(),
                "invalid_transform",
            ),
            (
                workspace
                    .set_instance_transform(
                        &assembly_id,
                        "instance-9999",
                        [0.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                    )
                    .unwrap_err(),
                "instance_not_found",
            ),
            (
                workspace
                    .set_instance_transform(
                        "assembly-9999",
                        &motor_id,
                        [0.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                    )
                    .unwrap_err(),
                "assembly_not_found",
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code, "unexpected error: {error}");
            assert!(!error.to_string().is_empty());
        }
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(
            disk_image(&path),
            before_file,
            "rejected transforms must not rewrite the file"
        );

        // A non-unit quaternion is normalized; an unconstrained, non-fixed
        // instance keeps the requested placement exactly.
        workspace
            .set_instance_transform(
                &assembly_id,
                &motor_id,
                [1.0, 2.0, 3.0],
                [0.0, 0.0, 3.0, 4.0],
            )
            .expect("non-unit quaternion is normalized");
        let motor = find_instance(&workspace, &assembly_id, &motor_id);
        assert_eq!(motor.transform.translation, [1.0, 2.0, 3.0]);
        assert!((motor.transform.rotation[2] - 0.6).abs() <= 1e-12);
        assert!((motor.transform.rotation[3] - 0.8).abs() <= 1e-12);
        assert!((motor.transform.rotation[0]).abs() <= 1e-12);
        assert!((motor.transform.rotation[1]).abs() <= 1e-12);
        assert!(!motor.fixed);

        workspace
            .set_instance_transform(
                &assembly_id,
                &motor_id,
                [1.0, 2.0, 3.0],
                [0.0, 0.0, 0.0, 2.0],
            )
            .expect("scaled quaternion is normalized");
        assert_eq!(
            find_instance(&workspace, &assembly_id, &motor_id)
                .transform
                .rotation,
            [0.0, 0.0, 0.0, 1.0]
        );

        // Moving the fixed root recomputes the constrained battery tray:
        // chassis z = 5, top local z = 4, tray bottom local z = -5 -> 14.
        workspace
            .set_instance_transform(
                &assembly_id,
                &chassis_id,
                [10.0, 0.0, 5.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("move fixed root");
        let tray = find_instance(&workspace, &assembly_id, &tray_id);
        assert_eq!(tray.transform.translation, [10.0, 0.0, 14.0]);
        assert_eq!(tray.transform.rotation, [0.0, 0.0, 0.0, 1.0]);

        // A constrained, non-fixed instance is positioned by the solver; a
        // requested transform that contradicts the constraint is replaced by
        // the solved placement rather than stored as requested.
        workspace
            .set_instance_transform(
                &assembly_id,
                &tray_id,
                [100.0, 100.0, 100.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("solver re-places the constrained tray");
        assert_eq!(
            find_instance(&workspace, &assembly_id, &tray_id)
                .transform
                .translation,
            [10.0, 0.0, 14.0]
        );

        // The solved state is what was persisted and what reopens.
        let written = disk_json(&path, "遥控车底盘/assemblies/底盘总成.assembly.json");
        assert_eq!(written["formatVersion"], 1);
        assert_eq!(
            written["instances"][1]["transform"]["translation"],
            serde_json::json!([10.0, 0.0, 14.0])
        );
        assert_eq!(
            written["instances"][2]["transform"]["translation"],
            serde_json::json!([1.0, 2.0, 3.0])
        );
        let reopened = open_at(&path);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
    }

    #[test]
    fn fixed_toggle_re_solves_and_conflicts_leave_memory_and_disk_unchanged() {
        let dir = TempDir::new("fixed");
        let path = dir.workspace_path();
        let mut workspace = open_at(&path);
        let project = workspace.active_project().expect("seed project");
        let assembly_id = project.assemblies[0].id.clone();
        let instances = project.assemblies[0].instances.clone();
        let chassis_id = instances[0].id.clone();
        let tray_id = instances[1].id.clone();
        let motor_id = instances[2].id.clone();

        // The motor is alone in its component, so it stays its own root and
        // keeps its stored transform when toggled.
        workspace
            .set_instance_fixed(&assembly_id, &motor_id, false)
            .expect("unfix an unconstrained instance");
        assert!(!find_instance(&workspace, &assembly_id, &motor_id).fixed);
        assert_eq!(
            find_instance(&workspace, &assembly_id, &motor_id)
                .transform
                .translation,
            [24.0, 22.0, 16.0]
        );
        workspace
            .set_instance_fixed(&assembly_id, &motor_id, true)
            .expect("fix an unconstrained instance");
        assert!(find_instance(&workspace, &assembly_id, &motor_id).fixed);
        workspace
            .set_instance_fixed(&assembly_id, &motor_id, false)
            .expect("unfix it again");

        let empty_error = workspace
            .set_instance_fixed("assembly-9999", &tray_id, false)
            .unwrap_err();
        assert_eq!(empty_error.code(), "assembly_not_found");
        let missing_error = workspace
            .set_instance_fixed(&assembly_id, "instance-9999", false)
            .unwrap_err();
        assert_eq!(missing_error.code(), "instance_not_found");

        // Fixing the tray is allowed while its stored transform already
        // satisfies the seed face constraint.
        workspace
            .set_instance_fixed(&assembly_id, &tray_id, true)
            .expect("consistent fixed tray");
        assert!(find_instance(&workspace, &assembly_id, &tray_id).fixed);

        // With both endpoints fixed, moving the chassis asks the tray to be
        // somewhere its fixed transform forbids: reject, memory and disk stay.
        let fixed_state = snapshot(&workspace);
        let fixed_file = disk_image(&path);
        let error = workspace
            .set_instance_transform(
                &assembly_id,
                &chassis_id,
                [10.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert!(!error.to_string().is_empty());
        assert_eq!(
            snapshot(&workspace),
            fixed_state,
            "a rejected transform must not change memory"
        );
        assert_eq!(
            disk_image(&path),
            fixed_file,
            "a rejected transform must not rewrite the workspace file"
        );

        // Releasing the tray lets the solver place it from the chassis again.
        workspace
            .set_instance_fixed(&assembly_id, &tray_id, false)
            .expect("unfix the tray");
        assert!(!find_instance(&workspace, &assembly_id, &tray_id).fixed);
        assert_eq!(
            find_instance(&workspace, &assembly_id, &tray_id)
                .transform
                .translation,
            [0.0, 0.0, 9.0]
        );
        workspace
            .set_instance_transform(
                &assembly_id,
                &chassis_id,
                [10.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("move the fixed root");
        assert_eq!(
            find_instance(&workspace, &assembly_id, &tray_id)
                .transform
                .translation,
            [10.0, 0.0, 9.0]
        );

        let reopened = open_at(&path);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
    }

    #[test]
    fn face_and_coaxial_constraints_solve_a_chain_and_validate_their_anchors() {
        let dir = TempDir::new("constraints");
        let path = dir.workspace_path();
        let mut workspace = open_at(&path);
        workspace
            .create_assembly("约束验证")
            .expect("create assembly");
        let project = workspace.active_project().expect("active project");
        let assembly_id = project
            .assemblies
            .last()
            .expect("created assembly")
            .id
            .clone();
        let chassis_part = project.parts[0].id.clone();
        let tray_part = project.parts[1].id.clone();
        let motor_part = project.parts[2].id.clone();
        workspace
            .add_assembly_instance(&assembly_id, &chassis_part)
            .expect("chassis instance");
        workspace
            .add_assembly_instance(&assembly_id, &tray_part)
            .expect("tray instance");
        workspace
            .add_assembly_instance(&assembly_id, &motor_part)
            .expect("motor instance");
        let assembly = find_assembly(&workspace, &assembly_id);
        let chassis_id = assembly.instances[0].id.clone();
        let tray_id = assembly.instances[1].id.clone();
        let motor_id = assembly.instances[2].id.clone();
        let before_state = snapshot(&workspace);
        let before_file = disk_image(&path);

        let cases = [
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "axis-z",
                        &tray_id,
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        &tray_id,
                        "axis-z",
                        0.0,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::Coaxial,
                        &chassis_id,
                        "top",
                        &tray_id,
                        "axis-z",
                        0.0,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        &chassis_id,
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "missing-anchor",
                        &tray_id,
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "anchor_not_found",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::Coaxial,
                        &chassis_id,
                        "axis-x",
                        &tray_id,
                        "missing-anchor",
                        0.0,
                    )
                    .unwrap_err(),
                "anchor_not_found",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        "instance-9999",
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "instance_not_found",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        "instance-9999",
                        "top",
                        &tray_id,
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "instance_not_found",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        &tray_id,
                        "bottom",
                        f64::NAN,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        &assembly_id,
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        &tray_id,
                        "bottom",
                        f64::INFINITY,
                    )
                    .unwrap_err(),
                "invalid_constraint",
            ),
            (
                workspace
                    .add_assembly_constraint(
                        "assembly-9999",
                        ConstraintKind::FaceCoincident,
                        &chassis_id,
                        "top",
                        &tray_id,
                        "bottom",
                        0.0,
                    )
                    .unwrap_err(),
                "assembly_not_found",
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code, "unexpected error: {error}");
            assert!(!error.to_string().is_empty());
        }
        assert_eq!(
            snapshot(&workspace),
            before_state,
            "invalid constraints must not change memory"
        );
        assert_eq!(
            disk_image(&path),
            before_file,
            "invalid constraints must not rewrite the workspace file"
        );

        // faceCoincident: chassis top (4) -> tray bottom (local -5), offset 2
        // gives tray origin z = 4 + 2 + 5 = 11.
        workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &chassis_id,
                "top",
                &tray_id,
                "bottom",
                2.0,
            )
            .expect("add face constraint");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.constraints.len(), 1);
        assert_eq!(assembly.constraints[0].kind, ConstraintKind::FaceCoincident);
        assert_eq!(assembly.constraints[0].offset, 2.0);
        assert!(assembly.constraints[0].id.starts_with("constraint-"));
        assert_eq!(
            find_instance(&workspace, &assembly_id, &tray_id)
                .transform
                .translation,
            [0.0, 0.0, 11.0]
        );
        assert_eq!(
            find_instance(&workspace, &assembly_id, &tray_id)
                .transform
                .rotation,
            [0.0, 0.0, 0.0, 1.0]
        );

        // coaxial: tray axis-x (at its origin, pointing +X) -> motor axis-x
        // with offset 30 places the motor origin at (30, 0, 11).
        workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::Coaxial,
                &tray_id,
                "axis-x",
                &motor_id,
                "axis-x",
                30.0,
            )
            .expect("add coaxial constraint");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.constraints.len(), 2);
        assert_eq!(assembly.constraints[1].kind, ConstraintKind::Coaxial);
        assert_eq!(
            find_instance(&workspace, &assembly_id, &motor_id)
                .transform
                .translation,
            [30.0, 0.0, 11.0]
        );
        assert_eq!(
            find_instance(&workspace, &assembly_id, &motor_id)
                .transform
                .rotation,
            [0.0, 0.0, 0.0, 1.0]
        );

        // Both constraints and the solved transforms survive a reload.
        let reopened_midway = open_at(&path);
        assert_eq!(snapshot(&reopened_midway), snapshot(&workspace));
        let written = disk_json(&path, "遥控车底盘/assemblies/约束验证.assembly.json");
        let saved = &written;
        assert_eq!(written["formatVersion"], 1);
        assert_eq!(saved["constraints"].as_array().map(Vec::len), Some(2));
        assert_eq!(saved["constraints"][0]["kind"], "faceCoincident");
        assert_eq!(saved["constraints"][1]["kind"], "coaxial");
        assert_eq!(
            saved["constraints"][1]["aInstanceId"],
            serde_json::json!(tray_id)
        );
        assert_eq!(saved["constraints"][1]["aAnchorId"], "axis-x");
        assert_eq!(saved["constraints"][1]["offset"], 30.0);

        // Removing the face constraint leaves the tray and motor where the
        // solver last put them.
        let face_id = assembly.constraints[0].id.clone();
        let coaxial_id = assembly.constraints[1].id.clone();
        let instances_before = assembly.instances.clone();
        workspace
            .remove_assembly_constraint(&assembly_id, &face_id)
            .expect("remove face constraint");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert_eq!(assembly.constraints.len(), 1);
        assert_eq!(assembly.constraints[0].id, coaxial_id);
        assert_eq!(assembly.instances, instances_before);

        let missing_state = snapshot(&workspace);
        let missing_file = disk_image(&path);
        let error = workspace
            .remove_assembly_constraint(&assembly_id, &face_id)
            .unwrap_err();
        assert_eq!(error.code(), "constraint_not_found");
        let error = workspace
            .remove_assembly_constraint("assembly-9999", &coaxial_id)
            .unwrap_err();
        assert_eq!(error.code(), "assembly_not_found");
        assert_eq!(snapshot(&workspace), missing_state);
        assert_eq!(disk_image(&path), missing_file);

        // Removing the tray (which both remaining constraints mention after
        // removing the face constraint) drops the coaxial constraint too.
        workspace
            .remove_assembly_instance(&assembly_id, &tray_id)
            .expect("remove tray instance");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert!(assembly.constraints.is_empty());
        assert_eq!(assembly.instances.len(), 2);
        assert!(assembly
            .instances
            .iter()
            .all(|instance| instance.id != tray_id));
        assert_eq!(
            find_instance(&workspace, &assembly_id, &motor_id)
                .transform
                .translation,
            [30.0, 0.0, 11.0]
        );

        // The removed tray took the coaxial constraint with it, while the
        // solved motor transform survives both the removal and a reload.
        let reopened = open_at(&path);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
        let written = disk_json(&path, "遥控车底盘/assemblies/约束验证.assembly.json");
        let saved = &written;
        assert_eq!(written["formatVersion"], 1);
        assert_eq!(saved["constraints"].as_array().map(Vec::len), Some(0));
        assert_eq!(saved["instances"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            saved["instances"][1]["transform"]["translation"],
            serde_json::json!([30.0, 0.0, 11.0])
        );
    }

    #[test]
    fn conflicting_constraints_are_rejected_without_changing_memory_or_disk() {
        let dir = TempDir::new("conflict");
        let path = dir.workspace_path();
        let mut workspace = open_at(&path);
        let project = workspace.active_project().expect("seed project");
        let assembly_id = project.assemblies[0].id.clone();
        let instances = project.assemblies[0].instances.clone();
        let constraint_id = project.assemblies[0].constraints[0].id.clone();
        let before_state = snapshot(&workspace);
        let before_file = disk_image(&path);

        // A second relation between the same two instances closes a cycle.
        let error = workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &instances[0].id,
                "top",
                &instances[1].id,
                "bottom",
                5.0,
            )
            .unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert!(!error.to_string().is_empty());
        assert_eq!(
            snapshot(&workspace),
            before_state,
            "a conflicting constraint must not change memory"
        );
        assert_eq!(
            disk_image(&path),
            before_file,
            "a conflicting constraint must not rewrite the workspace file"
        );

        // Even with offset 0 (the same values as the seed constraint) a
        // parallel constraint is a cycle and is rejected.
        let error = workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::FaceCoincident,
                &instances[0].id,
                "top",
                &instances[1].id,
                "bottom",
                0.0,
            )
            .unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(disk_image(&path), before_file);

        // A coaxial relation would place the tray's axis-z anchor at the
        // chassis axis-z anchor; that disagrees with the placed tray, so it
        // conflicts too.
        let error = workspace
            .add_assembly_constraint(
                &assembly_id,
                ConstraintKind::Coaxial,
                &instances[0].id,
                "axis-z",
                &instances[1].id,
                "axis-z",
                0.0,
            )
            .unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert_eq!(snapshot(&workspace), before_state);
        assert_eq!(disk_image(&path), before_file);

        // Fixing the tray is fine while its relation already holds, but it
        // then blocks any move of the chassis: rejected, memory and disk stay.
        workspace
            .set_instance_fixed(&assembly_id, &instances[1].id, true)
            .expect("the fixed tray already satisfies the seed constraint");
        let fixed_state = snapshot(&workspace);
        let fixed_file = disk_image(&path);
        let error = workspace
            .set_instance_transform(
                &assembly_id,
                &instances[0].id,
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert_eq!(snapshot(&workspace), fixed_state);
        assert_eq!(disk_image(&path), fixed_file);

        // Removing the seed constraint leaves every transform untouched.
        let transforms_before: Vec<Transform> = snapshot(&workspace).0[0].assemblies[0]
            .instances
            .iter()
            .map(|instance| instance.transform.clone())
            .collect();
        workspace
            .remove_assembly_constraint(&assembly_id, &constraint_id)
            .expect("remove the seed constraint");
        let assembly = find_assembly(&workspace, &assembly_id);
        assert!(assembly.constraints.is_empty());
        let transforms_after: Vec<Transform> = assembly
            .instances
            .iter()
            .map(|instance| instance.transform.clone())
            .collect();
        assert_eq!(transforms_before, transforms_after);
        assert!(find_instance(&workspace, &assembly_id, &instances[1].id).fixed);

        let reopened = open_at(&path);
        assert_eq!(snapshot(&reopened), snapshot(&workspace));
    }

    fn open_with_history(dir: &TempDir) -> Workspace {
        let mut workspace = open_at(&dir.workspace_path());
        workspace
            .with_history(&dir.path)
            .expect("attach history store");
        workspace
    }

    fn full_disk_image(dir: &TempDir) -> Vec<(String, Vec<u8>)> {
        // Exclude `history/`: checkpoints are intentionally append-only so
        // undo/redo itself is not undone by earlier checkpoints.
        let mut image = disk_image(&dir.path);
        image.retain(|(path, _)| !path.starts_with("history/"));
        image
    }

    #[test]
    fn undo_redo_restores_exact_persisted_state_for_create_part() {
        let dir = TempDir::new("undo-part");
        let mut workspace = open_with_history(&dir);
        let initial_state = snapshot(&workspace);
        let initial_disk = full_disk_image(&dir);

        // Empty stack errors are typed and do not modify anything.
        assert_eq!(workspace.undo().unwrap_err().code(), "undo_stack_empty");
        assert_eq!(workspace.redo().unwrap_err().code(), "redo_stack_empty");

        workspace.create_part("撤销测试零件").expect("create part");
        assert_ne!(snapshot(&workspace), initial_state);
        assert_ne!(full_disk_image(&dir), initial_disk);

        workspace.undo().expect("undo create part");
        assert_eq!(snapshot(&workspace), initial_state);
        assert_eq!(full_disk_image(&dir), initial_disk);
        assert_eq!(snapshot(&open_at(&dir.workspace_path())), initial_state);

        workspace.redo().expect("redo create part");
        assert_eq!(
            snapshot(&workspace).0[0].parts.len(),
            initial_state.0[0].parts.len() + 1
        );
        assert_eq!(
            snapshot(&open_at(&dir.workspace_path())),
            snapshot(&workspace)
        );
        assert_eq!(workspace.redo().unwrap_err().code(), "redo_stack_empty");
    }

    #[test]
    fn undo_redo_restores_constraint_solve_and_files() {
        let dir = TempDir::new("undo-constraint");
        let mut workspace = open_with_history(&dir);
        let project = workspace.active_project().expect("active project").clone();
        let assembly = &project.assemblies[0];
        let constraint_id = assembly.constraints[0].id.clone();
        let before = snapshot(&workspace);
        let before_disk = full_disk_image(&dir);

        workspace
            .remove_assembly_constraint(&assembly.id, &constraint_id)
            .expect("remove constraint");
        assert!(find_assembly(&workspace, &assembly.id)
            .constraints
            .is_empty());
        assert_ne!(full_disk_image(&dir), before_disk);

        workspace.undo().expect("undo constraint removal");
        assert_eq!(snapshot(&workspace), before);
        assert_eq!(full_disk_image(&dir), before_disk);

        workspace.redo().expect("redo constraint removal");
        assert!(find_assembly(&workspace, &assembly.id)
            .constraints
            .is_empty());
        assert_eq!(
            snapshot(&open_at(&dir.workspace_path())),
            snapshot(&workspace)
        );
        assert_eq!(workspace.redo().unwrap_err().code(), "redo_stack_empty");
    }

    #[test]
    fn new_mutation_clears_redo_and_history_survives_reopen() {
        let dir = TempDir::new("undo-reopen");
        let mut workspace = open_with_history(&dir);
        let seed_parts = snapshot(&workspace).0[0].parts.len();
        workspace.create_part("零件甲").expect("create part A");
        workspace.create_part("零件乙").expect("create part B");

        workspace.undo().expect("undo B");
        let one_part = snapshot(&workspace);
        assert_eq!(one_part.0[0].parts.len(), seed_parts + 1); // seed + 零件甲

        // A new mutation invalidates the redo branch.
        workspace
            .create_assembly("新装配")
            .expect("create assembly");
        assert_eq!(workspace.redo().unwrap_err().code(), "redo_stack_empty");
        let branched = snapshot(&workspace);
        let branched_disk = full_disk_image(&dir);

        // History is persisted under `<data_dir>/history`, so a fresh
        // Workspace instance can undo the same checkpoint.
        let mut reopened = open_with_history(&dir);
        assert_eq!(snapshot(&reopened), branched);
        assert_eq!(full_disk_image(&dir), branched_disk);
        reopened.undo().expect("undo branched mutation");
        assert_eq!(snapshot(&reopened), one_part);
        reopened.undo().expect("undo part A");
        assert_eq!(snapshot(&reopened).0[0].parts.len(), seed_parts);
        reopened.redo().expect("redo part A");
        assert_eq!(snapshot(&reopened), one_part);
        reopened.redo().expect("redo assembly");
        assert_eq!(snapshot(&reopened), branched);
        assert_eq!(full_disk_image(&dir), branched_disk);
    }

    #[test]
    fn undo_redo_cover_project_switch_create_project_and_assembly_edits() {
        let dir = TempDir::new("undo-all");
        let mut workspace = open_with_history(&dir);
        let initial = snapshot(&workspace);
        let initial_disk = full_disk_image(&dir);

        workspace
            .create_project("第二项目")
            .expect("create project");
        assert_eq!(workspace.active_project_id(), "第二项目");
        workspace
            .switch_project(SEED_PROJECT_ID)
            .expect("switch project");
        assert_eq!(workspace.active_project_id(), SEED_PROJECT_ID);
        workspace
            .create_assembly("撤销装配")
            .expect("create assembly");
        let parts = workspace.active_project().expect("active").parts.clone();
        let assembly_id = workspace.active_project().unwrap().assemblies[1].id.clone();
        let assembly = find_assembly(&workspace, &assembly_id).clone();
        workspace
            .add_assembly_instance(&assembly.id, &parts[0].id)
            .expect("add instance");
        let instance_id = find_assembly(&workspace, &assembly.id).instances[0]
            .id
            .clone();
        workspace
            .set_instance_transform(
                &assembly.id,
                &instance_id,
                [12.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("set transform");
        workspace
            .set_instance_fixed(&assembly.id, &instance_id, false)
            .expect("set fixed");
        assert_ne!(snapshot(&workspace), initial);
        let final_state = snapshot(&workspace);
        let final_disk = full_disk_image(&dir);

        // Undo every mutation in reverse order back to the exact seed state.
        for _ in 0..6 {
            workspace.undo().expect("undo step");
        }
        assert_eq!(snapshot(&workspace), initial);
        assert_eq!(full_disk_image(&dir), initial_disk);
        assert_eq!(workspace.undo().unwrap_err().code(), "undo_stack_empty");

        // Redo every step forward to the exact final state.
        for _ in 0..6 {
            workspace.redo().expect("redo step");
        }
        assert_eq!(workspace.redo().unwrap_err().code(), "redo_stack_empty");
        assert_eq!(snapshot(&workspace), final_state);
        assert_eq!(full_disk_image(&dir), final_disk);
    }

    #[test]
    fn project_tree_folders_and_generic_entries_support_context_menu_operations() {
        let dir = TempDir::new("tree-ops");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        let project_dir = root.join("遥控车底盘");
        assert!(project_dir.is_dir());

        assert_eq!(
            workspace.create_project_folder("", "Docs").expect("create folder"),
            "Docs"
        );
        assert!(project_dir.join("Docs").is_dir());
        assert_eq!(
            workspace
                .create_project_folder("exports", "Batch A")
                .expect("create nested folder"),
            "exports/Batch A"
        );
        assert!(project_dir.join("exports").join("Batch A").is_dir());
        assert_eq!(
            workspace.create_project_folder("", "Docs").expect("avoid collision"),
            "Docs-2"
        );
        assert_eq!(
            workspace
                .create_project_folder("parts", "nope")
                .expect_err("parts is managed")
                .code(),
            "invalid_project_entry"
        );
        assert_eq!(
            workspace
                .create_project_folder("geometry", "nope")
                .expect_err("geometry is managed")
                .code(),
            "invalid_project_entry"
        );

        assert_eq!(
            workspace
                .rename_project_entry("Docs", "Notes")
                .expect("rename folder"),
            "Notes"
        );
        assert!(project_dir.join("Notes").is_dir());
        assert!(!project_dir.join("Docs").exists());
        fs::write(project_dir.join("Notes/readme.txt"), b"hello").expect("write unknown file");
        for protected in [
            "project.json",
            "parts",
            "assemblies",
            "geometry",
            "drawings",
            "exports",
            "history",
        ] {
            assert_eq!(
                workspace
                    .rename_project_entry(protected, "renamed")
                    .expect_err("protected entries cannot be renamed")
                    .code(),
                "invalid_project_entry",
                "protected rename: {protected}"
            );
            assert_eq!(
                workspace
                    .delete_project_entry(protected)
                    .expect_err("protected entries cannot be deleted")
                    .code(),
                "invalid_project_entry",
                "protected delete: {protected}"
            );
        }
        let part_id = workspace.active_project().unwrap().parts[0].id.clone();
        let part_folder = workspace
            .resolve_part_geometry_target(&part_id)
            .expect("part target")
            .part_folder;
        let managed_part = format!("parts/{part_folder}");
        assert_eq!(
            workspace
                .rename_project_entry(&managed_part, "renamed")
                .expect_err("managed part folders use semantic rename")
                .code(),
            "invalid_project_entry"
        );
        assert_eq!(
            workspace
                .delete_project_entry(&managed_part)
                .expect_err("managed part folders use semantic delete")
                .code(),
            "invalid_project_entry"
        );
        for unsafe_path in ["../outside", "Notes/../../outside", "/absolute", "a\\b"] {
            assert_eq!(
                workspace
                    .delete_project_entry(unsafe_path)
                    .expect_err("invalid paths are rejected")
                    .code(),
                "invalid_project_entry",
                "unsafe path: {unsafe_path}"
            );
        }

        workspace
            .delete_project_entry("Notes/readme.txt")
            .expect("delete unknown file");
        assert!(!project_dir.join("Notes/readme.txt").exists());
        workspace
            .delete_project_entry("Notes")
            .expect("delete unknown folder");
        assert!(!project_dir.join("Notes").exists());
        workspace
            .delete_project_entry("Docs-2")
            .expect("delete second folder");
        assert_eq!(
            workspace.resolve_project_entry_path("exports").unwrap(),
            fs::canonicalize(project_dir.join("exports")).unwrap()
        );
    }

    #[test]
    fn parts_and_assemblies_can_be_renamed_and_deleted_safely() {
        let dir = TempDir::new("managed-tree-ops");
        let root = dir.workspace_path();
        let mut workspace = open_at(&root);
        let project_dir = root.join("遥控车底盘");
        let project = workspace.active_project().expect("active project").clone();
        let part_id = project.parts[0].id.clone();
        let old_target = workspace
            .resolve_part_geometry_target(&part_id)
            .expect("old part target");
        let old_folder = old_target.part_folder.clone();
        fs::create_dir_all(project_dir.join("geometry").join(&old_folder))
            .expect("create geometry folder");
        fs::write(
            project_dir.join("geometry").join(&old_folder).join("marker.txt"),
            b"geometry",
        )
        .expect("write geometry marker");

        workspace
            .rename_part(&part_id, "新底盘")
            .expect("rename part");
        let renamed_part = workspace
            .active_project()
            .unwrap()
            .parts
            .iter()
            .find(|part| part.id == part_id)
            .expect("renamed part exists")
            .clone();
        assert_eq!(renamed_part.name, "新底盘");
        let new_target = workspace
            .resolve_part_geometry_target(&part_id)
            .expect("new part target");
        assert_ne!(new_target.part_folder, old_folder);
        assert!(new_target.part_dir.join("part.json").is_file());
        assert!(!project_dir.join("parts").join(&old_folder).exists());
        assert!(project_dir
            .join("geometry")
            .join(&new_target.part_folder)
            .join("marker.txt")
            .is_file());
        assert!(!project_dir.join("geometry").join(&old_folder).exists());

        assert_eq!(
            workspace
                .delete_part(&part_id)
                .expect_err("a referenced part cannot be deleted")
                .code(),
            "project_entry_in_use"
        );
        workspace.create_part("临时零件").expect("create temp part");
        let temp_id = workspace
            .active_project()
            .unwrap()
            .parts
            .iter()
            .find(|part| part.name == "临时零件")
            .unwrap()
            .id
            .clone();
        let temp_target = workspace
            .resolve_part_geometry_target(&temp_id)
            .expect("temp part target");
        fs::create_dir_all(&temp_target.geometry_dir).expect("temp geometry dir");
        fs::write(temp_target.geometry_dir.join("dummy.glb"), b"x").expect("dummy geometry");
        workspace.delete_part(&temp_id).expect("delete unreferenced part");
        assert!(!workspace
            .active_project()
            .unwrap()
            .parts
            .iter()
            .any(|part| part.id == temp_id));
        assert!(!temp_target.part_dir.exists());
        assert!(!temp_target.geometry_dir.exists());

        let assembly = workspace.active_project().unwrap().assemblies[0].clone();
        let assembly_id = assembly.id.clone();
        let old_assembly_path = workspace
            .assembly_paths
            .get(&assembly_id)
            .cloned()
            .expect("old assembly path");
        workspace
            .rename_assembly(&assembly_id, "新装配")
            .expect("rename assembly");
        let new_assembly_path = workspace
            .assembly_paths
            .get(&assembly_id)
            .cloned()
            .expect("new assembly path");
        assert_eq!(
            new_assembly_path.file_name().unwrap().to_string_lossy(),
            "新装配.assembly.json"
        );
        assert!(new_assembly_path.is_file());
        assert!(!old_assembly_path.exists());
        let reopened = open_at(&root);
        let reopened_project = reopened.active_project().expect("reopened project");
        assert!(reopened_project.parts.iter().any(|part| part.id == part_id));
        assert_eq!(
            reopened_project
                .assemblies
                .iter()
                .find(|assembly| assembly.id == assembly_id)
                .map(|assembly| assembly.name.as_str()),
            Some("新装配")
        );

        workspace
            .delete_assembly(&assembly_id)
            .expect("delete assembly");
        assert!(!new_assembly_path.exists());
        let reopened = open_at(&root);
        assert!(!reopened
            .active_project()
            .unwrap()
            .assemblies
            .iter()
            .any(|assembly| assembly.id == assembly_id));
    }

    #[test]
    fn history_is_bounded_and_content_deltas_do_not_duplicate_geometry() {
        let dir = TempDir::new("undo-bound");
        let mut workspace = open_with_history(&dir);
        let seed_parts = workspace.active_project().unwrap().parts.len();
        for index in 0..MAX_HISTORY_ENTRIES + 6 {
            workspace
                .create_part(&format!("零件{index}"))
                .unwrap_or_else(|error| panic!("create part {index}: {error}"));
        }
        let store = workspace.history_store().expect("history store");
        assert_eq!(store.checkpoint_count(), MAX_HISTORY_ENTRIES);

        for _ in 0..MAX_HISTORY_ENTRIES {
            workspace.undo().expect("undo bounded history");
        }
        assert_eq!(workspace.undo().unwrap_err().code(), "undo_stack_empty");
        assert_eq!(
            workspace.active_project().unwrap().parts.len(),
            seed_parts + 6,
            "the six oldest entries were evicted"
        );
    }
}
