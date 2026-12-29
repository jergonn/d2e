//! Pure-Rust domain layer for 3D2Everything.
//!
//! This crate owns the project workspace: projects with their parts,
//! assemblies, rigid instances and anchor-based constraints, the validated
//! commands that mutate them, and a pure-file store. Every project is a real
//! folder with `project.json`, `parts/<folder>/part.json` and
//! `assemblies/<name>.assembly.json`; it has no Tauri dependency and the
//! desktop host supplies the projects root, the session file and the legacy
//! workspace path.
//!
//! Every mutation exposed to the host goes through [`Workspace`], which applies
//! the change to a candidate copy of [`CoreState`], writes only the affected
//! files and only then makes it live. Fields stay private so invariants (an
//! existing active project id, per-project unique ids) remain enforceable.

#![forbid(unsafe_code)]

mod delivery;
mod geometry;
mod history;
mod solver;
mod workspace;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

pub use delivery::{
    run_project_export, ProjectAssemblyExportJob, ProjectAssemblyInstanceJob, ProjectExportFile,
    ProjectExportJob, ProjectExportResult, ProjectPartExportJob,
};
pub use geometry::{
    run_part_export, run_sculta_generation, GeometryExport, GeometryExportFormat, GeometryMetadata,
    PartExportJob, PartGeometryTarget, PartGeometryView, PartScriptJob, PreparedPartGeometry,
    EXPORTS_DIR_NAME, GEOMETRY_DIR_NAME, GEOMETRY_FORMAT_VERSION, GEOMETRY_GLB_FILE_NAME,
    GEOMETRY_METADATA_FILE_NAME, GEOMETRY_PREVIEW_FILE_NAME, MAX_GEOMETRY_GLB_BYTES,
    MAX_SCULTA_SCRIPT_BYTES, PART_SCRIPT_FILE_NAME, SCULTA_BIN_ENV, SCULTA_PREVIEW_SIZE,
};
pub use history::{FileDelta, History, HistoryStore, MAX_HISTORY_ENTRIES};
pub use workspace::{
    sanitize_windows_name, ProjectFileKind, ProjectFileNode, Workspace, WorkspaceWarning,
};

/// Name of the workspace file inside the host-provided data directory.
pub const WORKSPACE_FILE_NAME: &str = "workspace.json";

/// App-level session file inside the host-provided data directory.
pub const SESSION_FILE_NAME: &str = "session.json";

/// Version written into `session.json`.
pub const SESSION_FORMAT_VERSION: u32 = 1;

/// Version written into `project.json`, `part.json` and `*.assembly.json`.
pub const PROJECT_FILE_FORMAT_VERSION: u32 = 1;

/// Default projects folder name below the OS Documents directory.
pub const DEFAULT_PROJECTS_DIR_NAME: &str = "3D2Everything";

/// Folder name (and therefore id) of the standard seeded project.
pub const SEED_PROJECT_ID: &str = "遥控车底盘";

/// Name of the per-project metadata file.
pub const PROJECT_FILE_NAME: &str = "project.json";

/// Name of the part file inside each part folder.
pub const PART_FILE_NAME: &str = "part.json";

/// Suffix of assembly files inside `<project>/assemblies/`.
pub const ASSEMBLY_FILE_SUFFIX: &str = ".assembly.json";

/// Project subdirectories created for every new project (empty for now).
pub const PROJECT_SUBDIRS: [&str; 6] = [
    "parts",
    "assemblies",
    "geometry",
    "drawings",
    "exports",
    "history",
];

/// Version written into every workspace file. Version 1 files are still
/// accepted and migrated on load.
pub const WORKSPACE_FORMAT_VERSION: u32 = 2;

/// Maximum length of a project name, counted in Unicode scalar values.
pub const MAX_PROJECT_NAME_CHARS: usize = 48;

/// Maximum length of a part name, counted in Unicode scalar values.
pub const MAX_PART_NAME_CHARS: usize = 48;

/// Maximum length of an assembly name, counted in Unicode scalar values.
pub const MAX_ASSEMBLY_NAME_CHARS: usize = 48;

const PLACEHOLDER_PART_DESCRIPTION: &str = "占位零件：由工作台创建，尚未定义几何与参数。";
const PLACEHOLDER_ASSEMBLY_DESCRIPTION: &str = "占位装配体：由工作台创建，尚未关联零件或装配约束。";

/// Small row offset (in millimetres) applied to each newly added instance so
/// that unconstrained instances do not all sit at the origin.
pub(crate) const INSTANCE_ROW_SPACING_MM: f64 = 40.0;

/// Identifies the geometric meaning of an anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnchorKind {
    Face,
    Axis,
    Point,
}

/// A named geometric feature on a part, in part-local coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Anchor {
    pub id: String,
    pub name: String,
    pub kind: AnchorKind,
    pub position: [f64; 3],
    pub direction: [f64; 3],
}

/// A placeholder part with predefined anchors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Part {
    pub id: String,
    pub name: String,
    pub description: String,
    pub anchors: Vec<Anchor>,
}

/// Rigid placement of a part in assembly space: translation plus a normalized
/// quaternion stored as `[x, y, z, w]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Transform {
    pub translation: [f64; 3],
    pub rotation: [f64; 4],
}

impl Transform {
    /// Identity placement (origin, zero rotation).
    pub fn identity() -> Self {
        Self {
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::identity()
    }
}

/// One placed copy of a part inside an assembly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssemblyInstance {
    pub id: String,
    pub part_id: String,
    pub name: String,
    pub transform: Transform,
    pub fixed: bool,
}

/// The two anchor-based rigid relations supported in this iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConstraintKind {
    FaceCoincident,
    Coaxial,
    PointCoincident,
}

/// `a` is the parent frame, `b` the child frame: the child is positioned
/// relative to the parent anchor, with `offset` along the parent anchor's
/// world direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssemblyConstraint {
    pub id: String,
    pub kind: ConstraintKind,
    pub a_instance_id: String,
    pub a_anchor_id: String,
    pub b_instance_id: String,
    pub b_anchor_id: String,
    pub offset: f64,
}

/// An assembly: placed part instances plus the constraints between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Assembly {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instances: Vec<AssemblyInstance>,
    pub constraints: Vec<AssemblyConstraint>,
}

/// A top-level project with its own parts and assemblies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub parts: Vec<Part>,
    pub assemblies: Vec<Assembly>,
}

/// Built-in content a newly created project starts with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectTemplate {
    /// A project with no parts and no assemblies.
    #[default]
    Empty,
    /// The same parts, assembly and per-project id counter as the built-in
    /// `遥控车底盘` sample project.
    SampleAssembly,
}

/// Metadata identifying a plugin.
///
/// Plugins are compiled into the desktop host; this manifest is informational
/// and is shown in the UI. There is no dynamic loading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
}

/// Typed domain errors. Variants are mapped to stable string codes for IPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    EmptyProjectName,
    ProjectNameTooLong {
        max: usize,
        actual: usize,
    },
    ProjectNameHasControlChars,
    DuplicateProjectName(String),
    ProjectNotFound(String),
    EmptyPartName,
    PartNameTooLong {
        max: usize,
        actual: usize,
    },
    PartNameHasControlChars,
    DuplicatePartName(String),
    EmptyAssemblyName,
    AssemblyNameTooLong {
        max: usize,
        actual: usize,
    },
    AssemblyNameHasControlChars,
    DuplicateAssemblyName(String),
    AssemblyNotFound(String),
    InstanceNotFound(String),
    PartNotFound(String),
    AnchorNotFound {
        instance: String,
        anchor: String,
    },
    ConstraintNotFound(String),
    /// A constraint is malformed or its anchors are the wrong kind.
    InvalidConstraint(String),
    /// The constraints cannot all be satisfied by rigid placements.
    ConstraintConflict(String),
    /// A translation or quaternion is non-finite, zero-length or invalid.
    InvalidTransform(String),
    /// An existing workspace file could not be read.
    WorkspaceRead {
        path: PathBuf,
        detail: String,
    },
    /// The workspace file could not be written atomically.
    WorkspaceSave {
        path: PathBuf,
        detail: String,
    },
    /// A corrupt workspace file could not be preserved before recovery.
    WorkspaceBackup {
        path: PathBuf,
        detail: String,
    },
    /// No usable Sculta executable was found (or it could not be started).
    ScultaNotAvailable {
        /// Locations that were checked, for a clear user-facing report.
        checked: Vec<String>,
    },
    /// Sculta rejected the recipe or failed while evaluating/exporting it.
    ScultaEvaluationFailed(String),
    /// Sculta ran but did not produce exactly one watertight solid.
    ScultaInvalidGeometry(String),
    /// The active part has no usable generated geometry artifact on disk.
    PartGeometryNotFound(String),
    /// A Sculta script is empty, too long, unreadable, or otherwise invalid.
    InvalidScultaScript(String),
    /// A geometry export could not be planned, exported, or verified.
    ExportFailed(String),
    /// A project file or folder no longer exists on disk.
    ProjectEntryNotFound(String),
    /// A project file/folder operation was rejected (protected path, unsafe
    /// path, duplicate name, or invalid new name).
    InvalidProjectEntry(String),
    /// A part or assembly cannot be removed because another entity uses it.
    ProjectEntryInUse(String),
    /// A filesystem operation on a project entry failed.
    FileOperationFailed(String),
    /// No undo checkpoint is available for the workspace.
    UndoStackEmpty(String),
    /// No redo checkpoint is available for the workspace.
    RedoStackEmpty(String),
}

impl CoreError {
    /// Stable machine-readable code, independent of the localized message.
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyProjectName | Self::ProjectNameHasControlChars => "invalid_project_name",
            Self::ProjectNameTooLong { .. } => "project_name_too_long",
            Self::DuplicateProjectName(_) => "duplicate_project_name",
            Self::ProjectNotFound(_) => "project_not_found",
            Self::EmptyPartName | Self::PartNameHasControlChars => "invalid_part_name",
            Self::PartNameTooLong { .. } => "part_name_too_long",
            Self::DuplicatePartName(_) => "duplicate_part_name",
            Self::EmptyAssemblyName | Self::AssemblyNameHasControlChars => "invalid_assembly_name",
            Self::AssemblyNameTooLong { .. } => "assembly_name_too_long",
            Self::DuplicateAssemblyName(_) => "duplicate_assembly_name",
            Self::AssemblyNotFound(_) => "assembly_not_found",
            Self::InstanceNotFound(_) => "instance_not_found",
            Self::PartNotFound(_) => "part_not_found",
            Self::AnchorNotFound { .. } => "anchor_not_found",
            Self::ConstraintNotFound(_) => "constraint_not_found",
            Self::InvalidConstraint(_) => "invalid_constraint",
            Self::ConstraintConflict(_) => "constraint_conflict",
            Self::InvalidTransform(_) => "invalid_transform",
            Self::WorkspaceRead { .. } => "workspace_read_failed",
            Self::WorkspaceSave { .. } => "workspace_save_failed",
            Self::WorkspaceBackup { .. } => "workspace_backup_failed",
            Self::ScultaNotAvailable { .. } => "sculta_not_available",
            Self::ScultaEvaluationFailed(_) => "sculta_evaluation_failed",
            Self::ScultaInvalidGeometry(_) => "sculta_invalid_geometry",
            Self::PartGeometryNotFound(_) => "part_geometry_not_found",
            Self::InvalidScultaScript(_) => "invalid_sculta_script",
            Self::ExportFailed(_) => "export_failed",
            Self::ProjectEntryNotFound(_) => "project_entry_not_found",
            Self::InvalidProjectEntry(_) => "invalid_project_entry",
            Self::ProjectEntryInUse(_) => "project_entry_in_use",
            Self::FileOperationFailed(_) => "file_operation_failed",
            Self::UndoStackEmpty(_) => "undo_stack_empty",
            Self::RedoStackEmpty(_) => "redo_stack_empty",
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProjectName => f.write_str("项目名称不能为空。"),
            Self::ProjectNameTooLong { max, actual } => {
                write!(f, "项目名称过长（{actual} 个字符，最多 {max} 个）。")
            }
            Self::ProjectNameHasControlChars => f.write_str("项目名称不能包含控制字符。"),
            Self::DuplicateProjectName(name) => write!(f, "已存在名为“{name}”的项目。"),
            Self::ProjectNotFound(id) => write!(f, "找不到项目“{id}”。"),
            Self::EmptyPartName => f.write_str("零件名称不能为空。"),
            Self::PartNameTooLong { max, actual } => {
                write!(f, "零件名称过长（{actual} 个字符，最多 {max} 个）。")
            }
            Self::PartNameHasControlChars => f.write_str("零件名称不能包含控制字符。"),
            Self::DuplicatePartName(name) => write!(f, "项目中已存在名为“{name}”的零件。"),
            Self::EmptyAssemblyName => f.write_str("装配体名称不能为空。"),
            Self::AssemblyNameTooLong { max, actual } => {
                write!(f, "装配体名称过长（{actual} 个字符，最多 {max} 个）。")
            }
            Self::AssemblyNameHasControlChars => f.write_str("装配体名称不能包含控制字符。"),
            Self::DuplicateAssemblyName(name) => {
                write!(f, "项目中已存在名为“{name}”的装配体。")
            }
            Self::AssemblyNotFound(id) => write!(f, "找不到装配体“{id}”。"),
            Self::InstanceNotFound(id) => write!(f, "找不到装配实例“{id}”。"),
            Self::PartNotFound(id) => write!(f, "找不到零件“{id}”。"),
            Self::AnchorNotFound { instance, anchor } => {
                write!(f, "找不到实例“{instance}”上的锚点“{anchor}”。")
            }
            Self::ConstraintNotFound(id) => write!(f, "找不到装配约束“{id}”。"),
            Self::InvalidConstraint(detail) => write!(f, "装配约束无效：{detail}。"),
            Self::ConstraintConflict(detail) => write!(f, "装配约束冲突：{detail}。"),
            Self::InvalidTransform(detail) => write!(f, "装配变换无效：{detail}。"),
            Self::WorkspaceRead { path, detail } => {
                write!(f, "无法读取工作区文件“{}”：{detail}。", path.display())
            }
            Self::WorkspaceSave { path, detail } => {
                write!(f, "无法保存工作区文件“{}”：{detail}。", path.display())
            }
            Self::WorkspaceBackup { path, detail } => {
                write!(
                    f,
                    "无法备份损坏的工作区文件“{}”：{detail}。",
                    path.display()
                )
            }
            Self::ScultaNotAvailable { checked } => {
                if checked.is_empty() {
                    write!(f, "Sculta 引擎不可用：未找到可用的 Sculta 可执行文件。")
                } else {
                    write!(
                        f,
                        "Sculta 引擎不可用：未找到可用的 Sculta 可执行文件。已检查：{}。",
                        checked.join("；")
                    )
                }
            }
            Self::ScultaEvaluationFailed(detail) => write!(f, "Sculta 评估失败：{detail}"),
            Self::ScultaInvalidGeometry(detail) => {
                write!(f, "Sculta 未生成有效的单实体水密几何：{detail}")
            }
            Self::PartGeometryNotFound(detail) => write!(f, "找不到可用的零件几何：{detail}"),
            Self::InvalidScultaScript(detail) => write!(f, "Sculta 脚本无效：{detail}"),
            Self::ExportFailed(detail) => write!(f, "导出几何失败：{detail}"),
            Self::ProjectEntryNotFound(path) => write!(f, "找不到项目文件或文件夹“{path}”。"),
            Self::InvalidProjectEntry(detail) => f.write_str(detail),
            Self::ProjectEntryInUse(detail) => f.write_str(detail),
            Self::FileOperationFailed(detail) => write!(f, "文件操作失败：{detail}"),
            Self::UndoStackEmpty(detail) | Self::RedoStackEmpty(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for CoreError {}

/// In-memory application domain state.
///
/// Fields are private and there is no public mutating method: callers outside
/// this crate can only read the state. Persisted changes go through
/// [`Workspace`], which keeps disk and memory in sync. Every mutation here
/// validates first and leaves `self` untouched on error.
#[derive(Debug, Clone)]
pub struct CoreState {
    projects: Vec<Project>,
    active_project_id: String,
    /// Per-project id counters, keyed by project id (folder name). Ids only
    /// have to be unique inside one project.
    next_ids: HashMap<String, u64>,
}

impl Default for CoreState {
    fn default() -> Self {
        Self::seeded()
    }
}

impl CoreState {
    /// An empty state used only while opening a projects root that has no
    /// project yet. The caller creates the first project immediately; normal
    /// workspaces always contain at least one project.
    pub(crate) fn empty() -> Self {
        Self {
            projects: Vec::new(),
            active_project_id: String::new(),
            next_ids: HashMap::new(),
        }
    }

    /// Build the example workspace: the `遥控车底盘` project with designed and
    /// reference-hardware placeholders plus one assembly whose chassis is
    /// fixed and whose battery tray is face-coincident with the chassis top.
    pub fn seeded() -> Self {
        let mut state = Self {
            projects: Vec::new(),
            active_project_id: SEED_PROJECT_ID.to_owned(),
            next_ids: HashMap::from([(SEED_PROJECT_ID.to_owned(), 1)]),
        };

        // The seeded project's id is its folder name on disk.
        let project_id = SEED_PROJECT_ID.to_owned();
        let chassis_id = state.alloc_id("part");
        let battery_tray_id = state.alloc_id("part");
        let motor_envelope_id = state.alloc_id("part");
        let servo_envelope_id = state.alloc_id("part");
        let drive_wheel_id = state.alloc_id("part");
        let assembly_id = state.alloc_id("assembly");

        // Instances and the seed constraint share the same monotonic id
        // counter as projects, parts and assemblies.
        let chassis_instance_id = state.alloc_id("instance");
        let battery_instance_id = state.alloc_id("instance");
        let motor_instance_id = state.alloc_id("instance");
        let servo_instance_id = state.alloc_id("instance");
        let wheel_instance_id = state.alloc_id("instance");
        let face_constraint_id = state.alloc_id("constraint");

        state.projects.push(Project {
            id: project_id.clone(),
            name: "遥控车底盘".to_owned(),
            parts: vec![
                Part {
                    id: chassis_id.clone(),
                    name: "底盘".to_owned(),
                    description: "设计件占位：承载电池托盘与电机、舵机安装位，尚未定义几何与参数。"
                        .to_owned(),
                    anchors: vec![
                        anchor("top", "顶面", AnchorKind::Face, [0.0, 0.0, 4.0], [0.0, 0.0, 1.0]),
                        anchor("bottom", "底面", AnchorKind::Face, [0.0, 0.0, -4.0], [0.0, 0.0, -1.0]),
                        anchor("axis-x", "X 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                        anchor("axis-z", "Z 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor("origin", "中心点", AnchorKind::Point, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor(
                            "motor-hole",
                            "电机安装孔轴",
                            AnchorKind::Axis,
                            [24.0, 22.0, 4.0],
                            [0.0, 0.0, 1.0],
                        ),
                        anchor(
                            "servo-hole",
                            "舵机安装孔轴",
                            AnchorKind::Axis,
                            [-24.0, 22.0, 4.0],
                            [0.0, 0.0, 1.0],
                        ),
                    ],
                },
                Part {
                    id: battery_tray_id.clone(),
                    name: "电池托盘".to_owned(),
                    description: "设计件占位：用于固定电池组并预留走线空间，尚未定义几何与参数。"
                        .to_owned(),
                    anchors: vec![
                        anchor("top", "顶面", AnchorKind::Face, [0.0, 0.0, 5.0], [0.0, 0.0, 1.0]),
                        anchor("bottom", "底面", AnchorKind::Face, [0.0, 0.0, -5.0], [0.0, 0.0, -1.0]),
                        anchor("axis-x", "X 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                        anchor("axis-z", "Z 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor("origin", "中心点", AnchorKind::Point, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                    ],
                },
                Part {
                    id: motor_envelope_id.clone(),
                    name: "电机包络件".to_owned(),
                    description: "参考硬件：按所选电机的外形与安装尺寸登记包络，仅用于空间校核。"
                        .to_owned(),
                    anchors: vec![
                        anchor("top", "顶面", AnchorKind::Face, [0.0, 0.0, 12.0], [0.0, 0.0, 1.0]),
                        anchor("bottom", "底面", AnchorKind::Face, [0.0, 0.0, -12.0], [0.0, 0.0, -1.0]),
                        anchor("axis-x", "X 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                        anchor("axis-z", "输出轴（Z 轴）", AnchorKind::Axis, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor("origin", "中心点", AnchorKind::Point, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                    ],
                },
                Part {
                    id: servo_envelope_id.clone(),
                    name: "舵机包络件".to_owned(),
                    description: "参考硬件：按标准舵机的外形尺寸登记包络，仅用于空间校核。"
                        .to_owned(),
                    anchors: vec![
                        anchor("top", "顶面", AnchorKind::Face, [0.0, 0.0, 10.0], [0.0, 0.0, 1.0]),
                        anchor("bottom", "底面", AnchorKind::Face, [0.0, 0.0, -10.0], [0.0, 0.0, -1.0]),
                        anchor("axis-x", "X 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                        anchor("axis-z", "输出轴（Z 轴）", AnchorKind::Axis, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor("origin", "中心点", AnchorKind::Point, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                    ],
                },
                Part {
                    id: drive_wheel_id.clone(),
                    name: "驱动轮".to_owned(),
                    description: "参考硬件：后轮采用现成轮胎与轮毂，此处仅登记外形包络。"
                        .to_owned(),
                    anchors: vec![
                        anchor("axis-x", "轮轴（X 轴）", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                        anchor("axis-z", "Z 轴", AnchorKind::Axis, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                        anchor("top", "顶面", AnchorKind::Face, [0.0, 0.0, 16.0], [0.0, 0.0, 1.0]),
                        anchor("bottom", "底面", AnchorKind::Face, [0.0, 0.0, -16.0], [0.0, 0.0, -1.0]),
                        anchor("origin", "中心点", AnchorKind::Point, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                    ],
                },
            ],
            assemblies: vec![Assembly {
                id: assembly_id,
                name: "底盘总成".to_owned(),
                description:
                    "装配体：汇总底盘、电池托盘以及电机、舵机和驱动轮包络；底盘固定，电池托盘以面贴合约束安装在底盘顶面。"
                        .to_owned(),
                instances: vec![
                    AssemblyInstance {
                        id: chassis_instance_id.clone(),
                        part_id: chassis_id,
                        name: "底盘".to_owned(),
                        transform: Transform::identity(),
                        fixed: true,
                    },
                    AssemblyInstance {
                        id: battery_instance_id.clone(),
                        part_id: battery_tray_id,
                        name: "电池托盘".to_owned(),
                        // Solved from the face constraint below: chassis top at
                        // z = 4 plus the tray bottom anchor at z = -5.
                        transform: Transform {
                            translation: [0.0, 0.0, 9.0],
                            rotation: [0.0, 0.0, 0.0, 1.0],
                        },
                        fixed: false,
                    },
                    AssemblyInstance {
                        id: motor_instance_id,
                        part_id: motor_envelope_id,
                        name: "电机包络件".to_owned(),
                        transform: Transform {
                            translation: [24.0, 22.0, 16.0],
                            rotation: [0.0, 0.0, 0.0, 1.0],
                        },
                        fixed: false,
                    },
                    AssemblyInstance {
                        id: servo_instance_id,
                        part_id: servo_envelope_id,
                        name: "舵机包络件".to_owned(),
                        transform: Transform {
                            translation: [-24.0, 22.0, 14.0],
                            rotation: [0.0, 0.0, 0.0, 1.0],
                        },
                        fixed: false,
                    },
                    AssemblyInstance {
                        id: wheel_instance_id,
                        part_id: drive_wheel_id,
                        name: "驱动轮".to_owned(),
                        transform: Transform {
                            translation: [62.0, 18.0, 0.0],
                            rotation: [0.0, 0.0, 0.0, 1.0],
                        },
                        fixed: false,
                    },
                ],
                constraints: vec![AssemblyConstraint {
                    id: face_constraint_id,
                    kind: ConstraintKind::FaceCoincident,
                    a_instance_id: chassis_instance_id,
                    a_anchor_id: "top".to_owned(),
                    b_instance_id: battery_instance_id,
                    b_anchor_id: "bottom".to_owned(),
                    offset: 0.0,
                }],
            }],
        });
        state.active_project_id = project_id;
        state
    }

    /// All projects in creation order.
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// Id of the active project. It always refers to an existing project.
    pub fn active_project_id(&self) -> &str {
        &self.active_project_id
    }

    /// The active project, looked up by id.
    pub fn active_project(&self) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.id == self.active_project_id)
    }

    fn active_project_index(&self) -> Result<usize, CoreError> {
        self.projects
            .iter()
            .position(|project| project.id == self.active_project_id)
            .ok_or_else(|| CoreError::ProjectNotFound(self.active_project_id.clone()))
    }

    /// Create a project and make it active. Its id is the Windows-safe
    /// sanitized display name, made unique among the in-memory projects; the
    /// persisted store additionally avoids collisions with foreign folders.
    /// See [`Workspace::create_project`] for the persistence-aware entry point.
    fn create_project(&mut self, raw_name: &str) -> Result<(), CoreError> {
        self.create_project_from_template(raw_name, ProjectTemplate::Empty)
    }

    /// Create a project from a built-in template and make it active. Name
    /// validation, duplicate detection and id allocation are identical to
    /// [`Self::create_project`]; the template only chooses the initial parts
    /// and assemblies. The `SampleAssembly` template reuses the built-in
    /// seed's content and next id counter verbatim, because ids only have to
    /// be unique inside one project. A failed creation leaves `self`
    /// untouched, including the id counters.
    fn create_project_from_template(
        &mut self,
        raw_name: &str,
        template: ProjectTemplate,
    ) -> Result<(), CoreError> {
        let name = validate_project_name(raw_name)?;
        let folded = name.to_lowercase();
        if self
            .projects
            .iter()
            .any(|project| project.name.to_lowercase() == folded)
        {
            return Err(CoreError::DuplicateProjectName(name));
        }
        let taken: std::collections::HashSet<String> = self
            .projects
            .iter()
            .map(|project| project.id.to_lowercase())
            .collect();
        let base = crate::workspace::sanitize_windows_name(&name, "project");
        let id = crate::workspace::unique_component(&base, &taken);
        let (parts, assemblies, next_id) = match template {
            ProjectTemplate::Empty => (Vec::new(), Vec::new(), 1),
            ProjectTemplate::SampleAssembly => {
                let seed = CoreState::seeded();
                let seed_id = seed.active_project_id().to_owned();
                let next_id = seed.active_next_id();
                let seed_project = seed
                    .projects
                    .into_iter()
                    .find(|project| project.id == seed_id)
                    .ok_or_else(|| CoreError::ProjectNotFound(seed_id.clone()))?;
                (seed_project.parts, seed_project.assemblies, next_id)
            }
        };
        self.projects.push(Project {
            id: id.clone(),
            name,
            parts,
            assemblies,
        });
        self.next_ids.insert(id.clone(), next_id);
        self.active_project_id = id;
        Ok(())
    }

    /// Give a project a different id (and therefore folder name). Per-project
    /// id counters follow the rename. Only used while the new project has not
    /// been written to disk yet.
    pub(crate) fn set_project_id(&mut self, old_id: &str, new_id: &str) {
        if let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.id == old_id)
        {
            project.id = new_id.to_owned();
        }
        if let Some(counter) = self.next_ids.remove(old_id) {
            self.next_ids.insert(new_id.to_owned(), counter);
        }
        if self.active_project_id == old_id {
            self.active_project_id = new_id.to_owned();
        }
    }

    /// Next serial the active project will hand out.
    pub(crate) fn active_next_id(&self) -> u64 {
        self.next_ids
            .get(&self.active_project_id)
            .copied()
            .unwrap_or(1)
    }

    /// Keep projects in the same deterministic (case-insensitive folder name)
    /// order the on-disk scan produces, so memory matches a reload.
    pub(crate) fn sort_projects(&mut self) {
        self.projects
            .sort_by_key(|project| (project.id.to_lowercase(), project.id.clone()));
    }

    /// Make an existing project active; unknown ids leave the selection alone.
    fn switch_project(&mut self, project_id: &str) -> Result<(), CoreError> {
        if !self.projects.iter().any(|project| project.id == project_id) {
            return Err(CoreError::ProjectNotFound(project_id.to_owned()));
        }
        self.active_project_id = project_id.to_owned();
        Ok(())
    }

    /// Add a placeholder part to the active project.
    fn create_part(&mut self, raw_name: &str) -> Result<(), CoreError> {
        let name = validate_item_name(raw_name, ItemKind::Part)?;
        let folded = name.to_lowercase();
        let index = self.active_project_index()?;
        if self.projects[index]
            .parts
            .iter()
            .any(|part| part.name.to_lowercase() == folded)
        {
            return Err(CoreError::DuplicatePartName(name.to_owned()));
        }
        let id = self.alloc_id("part");
        self.projects[index].parts.push(Part {
            id,
            name: name.to_owned(),
            description: PLACEHOLDER_PART_DESCRIPTION.to_owned(),
            anchors: default_anchors(),
        });
        Ok(())
    }

    /// Add an empty placeholder assembly to the active project.
    fn create_assembly(&mut self, raw_name: &str) -> Result<(), CoreError> {
        let name = validate_item_name(raw_name, ItemKind::Assembly)?;
        let folded = name.to_lowercase();
        let index = self.active_project_index()?;
        if self.projects[index]
            .assemblies
            .iter()
            .any(|assembly| assembly.name.to_lowercase() == folded)
        {
            return Err(CoreError::DuplicateAssemblyName(name.to_owned()));
        }
        let id = self.alloc_id("assembly");
        self.projects[index].assemblies.push(Assembly {
            id,
            name: name.to_owned(),
            description: PLACEHOLDER_ASSEMBLY_DESCRIPTION.to_owned(),
            instances: Vec::new(),
            constraints: Vec::new(),
        });
        Ok(())
    }

    /// Rename an existing part. Only the display name changes here; the
    /// persistence layer also renames its folder and geometry directory.
    pub(crate) fn rename_part(&mut self, part_id: &str, raw_name: &str) -> Result<(), CoreError> {
        let index = self.active_project_index()?;
        if !self.projects[index]
            .parts
            .iter()
            .any(|part| part.id == part_id)
        {
            return Err(CoreError::PartNotFound(part_id.to_owned()));
        }
        let name = validate_item_name(raw_name, ItemKind::Part)?;
        let folded = name.to_lowercase();
        if self.projects[index]
            .parts
            .iter()
            .any(|part| part.id != part_id && part.name.to_lowercase() == folded)
        {
            return Err(CoreError::DuplicatePartName(name.to_owned()));
        }
        if let Some(part) = self.projects[index]
            .parts
            .iter_mut()
            .find(|part| part.id == part_id)
        {
            part.name = name.to_owned();
        }
        Ok(())
    }

    /// Rename an existing assembly. The persistence layer renames its file as
    /// well and rewrites the stored display name.
    pub(crate) fn rename_assembly(
        &mut self,
        assembly_id: &str,
        raw_name: &str,
    ) -> Result<(), CoreError> {
        let index = self.active_project_index()?;
        if !self.projects[index]
            .assemblies
            .iter()
            .any(|assembly| assembly.id == assembly_id)
        {
            return Err(CoreError::AssemblyNotFound(assembly_id.to_owned()));
        }
        let name = validate_item_name(raw_name, ItemKind::Assembly)?;
        let folded = name.to_lowercase();
        if self.projects[index]
            .assemblies
            .iter()
            .any(|assembly| assembly.id != assembly_id && assembly.name.to_lowercase() == folded)
        {
            return Err(CoreError::DuplicateAssemblyName(name.to_owned()));
        }
        if let Some(assembly) = self.projects[index]
            .assemblies
            .iter_mut()
            .find(|assembly| assembly.id == assembly_id)
        {
            assembly.name = name.to_owned();
        }
        Ok(())
    }

    /// Remove a part only when no assembly instance references it.
    pub(crate) fn delete_part(&mut self, part_id: &str) -> Result<(), CoreError> {
        let index = self.active_project_index()?;
        let Some(part_name) = self.projects[index]
            .parts
            .iter()
            .find(|part| part.id == part_id)
            .map(|part| part.name.clone())
        else {
            return Err(CoreError::PartNotFound(part_id.to_owned()));
        };
        let users: Vec<String> = self.projects[index]
            .assemblies
            .iter()
            .filter(|assembly| {
                assembly
                    .instances
                    .iter()
                    .any(|instance| instance.part_id == part_id)
            })
            .map(|assembly| assembly.name.clone())
            .collect();
        if !users.is_empty() {
            return Err(CoreError::ProjectEntryInUse(format!(
                "零件“{part_name}”正被装配体“{}”使用，无法删除。请先移除这些装配体中的实例。",
                users.join("、")
            )));
        }
        self.projects[index]
            .parts
            .retain(|part| part.id != part_id);
        Ok(())
    }

    /// Remove an assembly and its contained instances/constraints.
    pub(crate) fn delete_assembly(&mut self, assembly_id: &str) -> Result<(), CoreError> {
        let index = self.active_project_index()?;
        let before = self.projects[index].assemblies.len();
        self.projects[index]
            .assemblies
            .retain(|assembly| assembly.id != assembly_id);
        if self.projects[index].assemblies.len() == before {
            return Err(CoreError::AssemblyNotFound(assembly_id.to_owned()));
        }
        Ok(())
    }

    fn assembly_index(&self, project_index: usize, assembly_id: &str) -> Result<usize, CoreError> {
        self.projects[project_index]
            .assemblies
            .iter()
            .position(|assembly| assembly.id == assembly_id)
            .ok_or_else(|| CoreError::AssemblyNotFound(assembly_id.to_owned()))
    }

    fn instance_index(
        &self,
        project_index: usize,
        assembly_index: usize,
        instance_id: &str,
    ) -> Result<usize, CoreError> {
        self.projects[project_index].assemblies[assembly_index]
            .instances
            .iter()
            .position(|instance| instance.id == instance_id)
            .ok_or_else(|| CoreError::InstanceNotFound(instance_id.to_owned()))
    }

    /// Add a new instance of an existing part to an assembly. The first
    /// instance of an assembly is fixed; later ones get a small row offset so
    /// that unconstrained instances do not all overlap at the origin.
    fn add_assembly_instance(&mut self, assembly_id: &str, part_id: &str) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let (part_name, row) = {
            let project = &self.projects[project_index];
            let part = project
                .parts
                .iter()
                .find(|part| part.id == part_id)
                .ok_or_else(|| CoreError::PartNotFound(part_id.to_owned()))?;
            (
                part.name.clone(),
                project.assemblies[assembly_index].instances.len(),
            )
        };
        let id = self.alloc_id("instance");
        let instance = AssemblyInstance {
            id,
            part_id: part_id.to_owned(),
            name: part_name,
            transform: Transform {
                translation: [row as f64 * INSTANCE_ROW_SPACING_MM, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
            },
            fixed: row == 0,
        };
        self.projects[project_index].assemblies[assembly_index]
            .instances
            .push(instance);
        Ok(())
    }

    /// Remove an instance and every constraint that mentions it. The other
    /// instances keep the transforms they already have.
    fn remove_assembly_instance(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
    ) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let instance_index = self.instance_index(project_index, assembly_index, instance_id)?;
        let assembly = &mut self.projects[project_index].assemblies[assembly_index];
        assembly.instances.remove(instance_index);
        assembly.constraints.retain(|constraint| {
            constraint.a_instance_id != instance_id && constraint.b_instance_id != instance_id
        });
        Ok(())
    }

    /// Replace an instance's stored transform (normalizing the quaternion) and
    /// immediately re-solve the assembly. Constraints may reposition any
    /// non-fixed instance, so the committed transform is the solved one.
    fn set_instance_transform(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
        translation: [f64; 3],
        rotation: [f64; 4],
    ) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let instance_index = self.instance_index(project_index, assembly_index, instance_id)?;
        if translation.iter().any(|value| !value.is_finite()) {
            return Err(CoreError::InvalidTransform(
                "平移量必须由有限数值组成".to_owned(),
            ));
        }
        let rotation = normalize_quaternion(rotation).ok_or_else(|| {
            CoreError::InvalidTransform("旋转四元数必须由有限数值组成且不能为零向量".to_owned())
        })?;
        let mut assembly = self.projects[project_index].assemblies[assembly_index].clone();
        assembly.instances[instance_index].transform = Transform {
            translation,
            rotation,
        };
        solver::solve_assembly(&self.projects[project_index].parts, &mut assembly)?;
        self.projects[project_index].assemblies[assembly_index] = assembly;
        Ok(())
    }

    /// Change whether an instance is fixed and re-solve the assembly. Turning
    /// a fixed instance loose can change which instance is the root of its
    /// component, so the solved transforms are committed as a whole.
    fn set_instance_fixed(
        &mut self,
        assembly_id: &str,
        instance_id: &str,
        fixed: bool,
    ) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let instance_index = self.instance_index(project_index, assembly_index, instance_id)?;
        let mut assembly = self.projects[project_index].assemblies[assembly_index].clone();
        assembly.instances[instance_index].fixed = fixed;
        solver::solve_assembly(&self.projects[project_index].parts, &mut assembly)?;
        self.projects[project_index].assemblies[assembly_index] = assembly;
        Ok(())
    }

    /// Add a constraint, solve the assembly and only then allocate its id, so
    /// a rejected constraint leaves the state (including the id counter) as
    /// it was.
    fn add_assembly_constraint(
        &mut self,
        assembly_id: &str,
        kind: ConstraintKind,
        a_instance_id: &str,
        a_anchor_id: &str,
        b_instance_id: &str,
        b_anchor_id: &str,
        offset: f64,
    ) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let a_index = self.instance_index(project_index, assembly_index, a_instance_id)?;
        let b_index = self.instance_index(project_index, assembly_index, b_instance_id)?;
        if a_index == b_index {
            return Err(CoreError::InvalidConstraint(
                "约束必须连接两个不同的实例".to_owned(),
            ));
        }
        if !offset.is_finite() {
            return Err(CoreError::InvalidConstraint(
                "偏移量必须为有限数值".to_owned(),
            ));
        }
        let mut assembly = self.projects[project_index].assemblies[assembly_index].clone();
        assembly.constraints.push(AssemblyConstraint {
            // Filled in with the allocated id only after the solve succeeds.
            id: String::new(),
            kind,
            a_instance_id: a_instance_id.to_owned(),
            a_anchor_id: a_anchor_id.to_owned(),
            b_instance_id: b_instance_id.to_owned(),
            b_anchor_id: b_anchor_id.to_owned(),
            offset,
        });
        solver::solve_assembly(&self.projects[project_index].parts, &mut assembly)?;
        let id = self.alloc_id("constraint");
        if let Some(constraint) = assembly.constraints.last_mut() {
            constraint.id = id;
        }
        self.projects[project_index].assemblies[assembly_index] = assembly;
        Ok(())
    }

    /// Remove a constraint. Instance transforms are intentionally left where
    /// they are; the removed relation simply stops driving them.
    fn remove_assembly_constraint(
        &mut self,
        assembly_id: &str,
        constraint_id: &str,
    ) -> Result<(), CoreError> {
        let project_index = self.active_project_index()?;
        let assembly_index = self.assembly_index(project_index, assembly_id)?;
        let assembly = &mut self.projects[project_index].assemblies[assembly_index];
        let index = assembly
            .constraints
            .iter()
            .position(|constraint| constraint.id == constraint_id)
            .ok_or_else(|| CoreError::ConstraintNotFound(constraint_id.to_owned()))?;
        assembly.constraints.remove(index);
        Ok(())
    }

    /// Per-project monotonic counter; serialized in `project.json` so ids of
    /// different kinds never collide inside one project across restarts.
    fn alloc_id(&mut self, prefix: &str) -> String {
        let counter = self
            .next_ids
            .entry(self.active_project_id.clone())
            .or_insert(1);
        let id = format!("{prefix}-{:04}", *counter);
        *counter += 1;
        id
    }
}

/// Validate a project display name and return it trimmed.
pub(crate) fn validate_project_name(raw_name: &str) -> Result<String, CoreError> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err(CoreError::EmptyProjectName);
    }
    let actual = name.chars().count();
    if actual > MAX_PROJECT_NAME_CHARS {
        return Err(CoreError::ProjectNameTooLong {
            max: MAX_PROJECT_NAME_CHARS,
            actual,
        });
    }
    if name.chars().any(char::is_control) {
        return Err(CoreError::ProjectNameHasControlChars);
    }
    Ok(name.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Part,
    Assembly,
}

impl ItemKind {
    fn max_name_chars(self) -> usize {
        match self {
            Self::Part => MAX_PART_NAME_CHARS,
            Self::Assembly => MAX_ASSEMBLY_NAME_CHARS,
        }
    }
}

/// Validate and trim a part or assembly name. Empty names, names over the
/// kind's limit and names containing control characters are rejected.
fn validate_item_name(raw_name: &str, kind: ItemKind) -> Result<&str, CoreError> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err(match kind {
            ItemKind::Part => CoreError::EmptyPartName,
            ItemKind::Assembly => CoreError::EmptyAssemblyName,
        });
    }
    let actual = name.chars().count();
    let max = kind.max_name_chars();
    if actual > max {
        return Err(match kind {
            ItemKind::Part => CoreError::PartNameTooLong { max, actual },
            ItemKind::Assembly => CoreError::AssemblyNameTooLong { max, actual },
        });
    }
    if name.chars().any(char::is_control) {
        return Err(match kind {
            ItemKind::Part => CoreError::PartNameHasControlChars,
            ItemKind::Assembly => CoreError::AssemblyNameHasControlChars,
        });
    }
    Ok(name)
}

/// Shorthand used by the seeded parts and their anchors.
fn anchor(
    id: &str,
    name: &str,
    kind: AnchorKind,
    position: [f64; 3],
    direction: [f64; 3],
) -> Anchor {
    Anchor {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        position,
        direction,
    }
}

/// Anchors every newly created (or migrated) part starts with. They are
/// predefined in this iteration; editing anchors is later work.
pub(crate) fn default_anchors() -> Vec<Anchor> {
    vec![
        anchor(
            "top",
            "顶面",
            AnchorKind::Face,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        ),
        anchor(
            "bottom",
            "底面",
            AnchorKind::Face,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
        ),
        anchor(
            "axis-x",
            "X 轴",
            AnchorKind::Axis,
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
        ),
        anchor(
            "axis-z",
            "Z 轴",
            AnchorKind::Axis,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        ),
        anchor(
            "origin",
            "中心点",
            AnchorKind::Point,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        ),
    ]
}

/// Normalize a quaternion. Non-finite components and the zero quaternion are
/// rejected; the caller stores the returned unit quaternion.
pub(crate) fn normalize_quaternion(rotation: [f64; 4]) -> Option<[f64; 4]> {
    if rotation.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let norm = rotation
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some([
        rotation[0] / norm,
        rotation[1] / norm,
        rotation[2] / norm,
        rotation[3] / norm,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_state_is_the_remote_control_car_project() {
        let state = CoreState::seeded();
        assert_eq!(state.projects().len(), 1);

        let project = state
            .active_project()
            .expect("the seeded project must be active");
        assert_eq!(state.active_project_id(), project.id);
        assert_eq!(project.name, "遥控车底盘");

        let part_names: Vec<&str> = project
            .parts
            .iter()
            .map(|part| part.name.as_str())
            .collect();
        assert_eq!(
            part_names,
            vec!["底盘", "电池托盘", "电机包络件", "舵机包络件", "驱动轮"]
        );
        assert!(
            project
                .parts
                .iter()
                .any(|part| part.description.contains("设计件")),
            "the seed must mark designed placeholders"
        );
        assert!(
            project
                .parts
                .iter()
                .any(|part| part.description.contains("参考硬件")),
            "the seed must distinguish reference hardware"
        );

        assert_eq!(project.assemblies.len(), 1);
        let assembly = &project.assemblies[0];
        assert_eq!(assembly.name, "底盘总成");
        assert_eq!(
            assembly.instances.len(),
            project.parts.len(),
            "the chassis assembly places every seeded part once"
        );
        for part in &project.parts {
            assert!(
                assembly
                    .instances
                    .iter()
                    .any(|instance| instance.part_id == part.id),
                "the seeded assembly must contain an instance of `{}`",
                part.name
            );
            assert!(
                part.anchors.len() >= 4,
                "seeded part `{}` needs useful anchors",
                part.name
            );
            for anchor in &part.anchors {
                let length = anchor
                    .direction
                    .iter()
                    .map(|value| value * value)
                    .sum::<f64>()
                    .sqrt();
                assert!(
                    (length - 1.0).abs() <= 1e-9,
                    "anchor `{}` on `{}` must have a unit direction",
                    anchor.id,
                    part.name
                );
            }
            assert!(!part.description.trim().is_empty());
        }
        assert!(!assembly.description.trim().is_empty());

        // The chassis is the only fixed instance; the battery tray is placed
        // on the chassis top face (z = 4) with its bottom anchor (local
        // z = -5), so its origin ends up at z = 9.
        assert!(assembly.instances[0].fixed, "the chassis is fixed");
        assert_eq!(assembly.instances[0].transform, Transform::identity());
        assert!(assembly.instances[1..]
            .iter()
            .all(|instance| !instance.fixed));
        assert_eq!(assembly.instances[1].part_id, project.parts[1].id);
        assert_eq!(assembly.instances[1].transform.translation, [0.0, 0.0, 9.0]);
        assert_eq!(
            assembly.instances[1].transform.rotation,
            [0.0, 0.0, 0.0, 1.0]
        );

        // One seed constraint: chassis top face ↔ battery tray bottom face.
        assert_eq!(assembly.constraints.len(), 1);
        let constraint = &assembly.constraints[0];
        assert_eq!(constraint.kind, ConstraintKind::FaceCoincident);
        assert_eq!(constraint.a_instance_id, assembly.instances[0].id);
        assert_eq!(constraint.a_anchor_id, "top");
        assert_eq!(constraint.b_instance_id, assembly.instances[1].id);
        assert_eq!(constraint.b_anchor_id, "bottom");
        assert_eq!(constraint.offset, 0.0);

        // The seed must already satisfy its own constraints.
        let mut solved = assembly.clone();
        solver::solve_assembly(&project.parts, &mut solved)
            .expect("the seeded assembly must be solvable");
        assert_eq!(solved.instances, assembly.instances);

        let mut ids = vec![project.id.clone()];
        ids.extend(project.parts.iter().map(|part| part.id.clone()));
        ids.extend(project.assemblies.iter().map(|a| a.id.clone()));
        ids.extend(
            project
                .assemblies
                .iter()
                .flat_map(|assembly| assembly.instances.iter().map(|i| i.id.clone())),
        );
        ids.extend(
            project
                .assemblies
                .iter()
                .flat_map(|assembly| assembly.constraints.iter().map(|c| c.id.clone())),
        );
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "seeded ids must be unique");

        let default_state = CoreState::default();
        assert_eq!(default_state.projects(), state.projects());
        assert_eq!(default_state.active_project_id(), state.active_project_id());
    }

    #[test]
    fn create_project_trims_the_name_and_activates_the_new_empty_project() {
        let mut state = CoreState::seeded();
        let seed_id = state.active_project_id().to_owned();

        state.create_project("  新项目  ").expect("valid name");
        let created = state.active_project().expect("created project is active");
        assert!(created.parts.is_empty());
        assert!(created.assemblies.is_empty());
        assert_eq!(created.name, "新项目");
        assert_ne!(created.id, seed_id);
        let first_id = created.id.clone();
        assert_eq!(state.projects().len(), 2);
        assert_eq!(state.projects()[0].id, seed_id);

        state.create_project("新项目 2").expect("valid name");
        let second = state.active_project().expect("second project is active");
        assert_eq!(state.projects().len(), 3);
        assert_eq!(second.name, "新项目 2");
        assert_ne!(second.id, first_id);
        assert_eq!(state.active_project_id(), second.id);
    }

    #[test]
    fn create_project_rejects_invalid_names_without_changing_state() {
        let mut state = CoreState::seeded();
        let projects_before = state.projects().to_vec();
        let active_before = state.active_project_id().to_owned();

        assert_eq!(
            state.create_project("").unwrap_err(),
            CoreError::EmptyProjectName
        );
        assert_eq!(
            state.create_project(" \t\n ").unwrap_err(),
            CoreError::EmptyProjectName
        );
        assert_eq!(
            state.create_project("bad\u{0007}name").unwrap_err(),
            CoreError::ProjectNameHasControlChars
        );
        assert_eq!(
            state.create_project("遥控车底盘").unwrap_err(),
            CoreError::DuplicateProjectName("遥控车底盘".to_owned())
        );
        assert_eq!(
            state.create_project("  遥控车底盘  ").unwrap_err(),
            CoreError::DuplicateProjectName("遥控车底盘".to_owned())
        );

        let too_long = "零".repeat(MAX_PROJECT_NAME_CHARS + 1);
        assert_eq!(
            state.create_project(&too_long).unwrap_err(),
            CoreError::ProjectNameTooLong {
                max: MAX_PROJECT_NAME_CHARS,
                actual: MAX_PROJECT_NAME_CHARS + 1,
            }
        );

        assert_eq!(state.projects(), projects_before.as_slice());
        assert_eq!(state.active_project_id(), active_before);

        // The limit counts characters, not bytes: exactly at the limit is fine.
        let at_limit = "零".repeat(MAX_PROJECT_NAME_CHARS);
        state
            .create_project(&at_limit)
            .expect("name at the limit is valid");
        assert_eq!(state.projects().len(), 2);
        assert_eq!(
            state.active_project().expect("active project").name,
            at_limit
        );
    }

    #[test]
    fn project_template_serde_uses_the_documented_camel_case_names() {
        assert_eq!(
            serde_json::to_value(ProjectTemplate::Empty).expect("serialize empty"),
            serde_json::json!("empty")
        );
        assert_eq!(
            serde_json::to_value(ProjectTemplate::SampleAssembly)
                .expect("serialize sample assembly"),
            serde_json::json!("sampleAssembly")
        );
        assert_eq!(
            serde_json::from_value::<ProjectTemplate>(serde_json::json!("empty"))
                .expect("deserialize empty"),
            ProjectTemplate::Empty
        );
        assert_eq!(
            serde_json::from_value::<ProjectTemplate>(serde_json::json!("sampleAssembly"))
                .expect("deserialize sample assembly"),
            ProjectTemplate::SampleAssembly
        );
        assert_eq!(ProjectTemplate::default(), ProjectTemplate::Empty);
        assert!(
            serde_json::from_value::<ProjectTemplate>(serde_json::json!("sample_assembly"))
                .is_err()
        );
        assert!(serde_json::from_value::<ProjectTemplate>(serde_json::json!("")).is_err());
    }

    #[test]
    fn sample_assembly_template_copies_the_seed_content_and_next_id() {
        let mut state = CoreState::seeded();
        let seed = state.projects()[0].clone();
        let seed_next_id = state.active_next_id();
        assert_eq!(
            seed_next_id, 13,
            "the seed consumes part-0001..0005, assembly-0006, instance-0007..0011 and constraint-0012"
        );

        state
            .create_project_from_template("  示例副本  ", ProjectTemplate::SampleAssembly)
            .expect("valid name");

        let created = state
            .active_project()
            .expect("the created project is active");
        assert_eq!(
            created.name, "示例副本",
            "display name is the user-supplied name"
        );
        assert_eq!(
            created.id, "示例副本",
            "folder id is the sanitized unique name"
        );
        assert_ne!(created.id, seed.id);
        assert_eq!(created.parts.len(), 5);
        assert_eq!(created.assemblies.len(), 1);
        assert_eq!(
            created.parts, seed.parts,
            "the same five parts with anchors"
        );
        assert_eq!(
            created.assemblies, seed.assemblies,
            "the same assembly, instances, transforms and constraint"
        );
        assert_eq!(created.parts[0].id, "part-0001");
        assert_eq!(created.assemblies[0].id, "assembly-0006");
        assert_eq!(created.assemblies[0].instances.len(), 5);
        assert_eq!(created.assemblies[0].constraints.len(), 1);
        assert_eq!(state.projects().len(), 2);
        assert_eq!(state.active_project_id(), created.id);
        assert_eq!(
            state.active_next_id(),
            seed_next_id,
            "the new project starts from the seed's next id counter"
        );

        // The first added item continues at the seed counter, so it can never
        // collide with an id already present in the copied project.
        state.create_part("新增零件").expect("valid part name");
        assert_eq!(
            state
                .active_project()
                .expect("active")
                .parts
                .last()
                .expect("new part")
                .id,
            "part-0013"
        );
        // The original sample keeps its own counter and content.
        state.switch_project(&seed.id).expect("seed exists");
        assert_eq!(state.active_next_id(), seed_next_id);
        assert_eq!(
            state.active_project().expect("seed active").parts,
            seed.parts
        );
    }

    #[test]
    fn empty_template_behaves_exactly_like_create_project() {
        let mut plain = CoreState::seeded();
        let mut templated = CoreState::seeded();
        plain.create_project("  空白项目  ").expect("valid name");
        templated
            .create_project_from_template("  空白项目  ", ProjectTemplate::Empty)
            .expect("valid name");

        assert_eq!(templated.projects(), plain.projects());
        assert_eq!(templated.active_project_id(), plain.active_project_id());
        assert_eq!(
            templated.active_next_id(),
            plain.active_next_id(),
            "both paths use the same fresh counter"
        );
        let created = templated
            .active_project()
            .expect("created project is active");
        assert!(created.parts.is_empty());
        assert!(created.assemblies.is_empty());
        assert_eq!(created.name, "空白项目");
        assert_ne!(created.id, SEED_PROJECT_ID);
        assert_eq!(templated.active_next_id(), 1);
    }

    #[test]
    fn sample_template_rejects_the_same_names_without_changing_state() {
        let mut state = CoreState::seeded();
        let projects_before = state.projects().to_vec();
        let active_before = state.active_project_id().to_owned();
        let next_before = state.active_next_id();

        let create = |state: &mut CoreState, name: &str| {
            state.create_project_from_template(name, ProjectTemplate::SampleAssembly)
        };
        assert_eq!(
            create(&mut state, "").unwrap_err(),
            CoreError::EmptyProjectName
        );
        assert_eq!(
            create(&mut state, " \t\n ").unwrap_err(),
            CoreError::EmptyProjectName
        );
        assert_eq!(
            create(&mut state, "bad\u{0007}name").unwrap_err(),
            CoreError::ProjectNameHasControlChars
        );
        assert_eq!(
            create(&mut state, "遥控车底盘").unwrap_err(),
            CoreError::DuplicateProjectName("遥控车底盘".to_owned())
        );
        assert_eq!(
            create(&mut state, "  遥控车底盘  ").unwrap_err(),
            CoreError::DuplicateProjectName("遥控车底盘".to_owned())
        );
        let too_long = "零".repeat(MAX_PROJECT_NAME_CHARS + 1);
        assert_eq!(
            create(&mut state, &too_long).unwrap_err(),
            CoreError::ProjectNameTooLong {
                max: MAX_PROJECT_NAME_CHARS,
                actual: MAX_PROJECT_NAME_CHARS + 1,
            }
        );

        assert_eq!(state.projects(), projects_before.as_slice());
        assert_eq!(state.active_project_id(), active_before);
        assert_eq!(state.active_next_id(), next_before);
    }

    #[test]
    fn switch_project_validates_and_keeps_state_on_error() {
        let mut state = CoreState::seeded();
        let seed_id = state.active_project_id().to_owned();
        state.create_project("第二个项目").expect("valid name");
        let second_id = state.active_project_id().to_owned();
        assert_ne!(second_id, seed_id);

        let error = state.switch_project("project-9999").unwrap_err();
        assert_eq!(error, CoreError::ProjectNotFound("project-9999".to_owned()));
        assert_eq!(
            state.active_project_id(),
            second_id,
            "a failed switch must not change the active project"
        );
        assert_eq!(
            state.switch_project("").unwrap_err(),
            CoreError::ProjectNotFound(String::new())
        );
        assert_eq!(state.active_project_id(), second_id);

        state
            .switch_project(&seed_id)
            .expect("seeded project exists");
        assert_eq!(state.active_project().expect("active").name, "遥控车底盘");
        assert_eq!(state.active_project_id(), seed_id);
        assert_eq!(state.projects().len(), 2);
    }

    #[test]
    fn create_part_and_assembly_validate_names_per_kind_and_project() {
        let mut state = CoreState::seeded();
        let seed_id = state.active_project_id().to_owned();
        state
            .create_project("扩展项目")
            .expect("valid project name");

        state.create_part("  悬挂摆臂  ").expect("valid part name");
        state
            .create_assembly("  悬挂总成  ")
            .expect("valid assembly name");
        {
            let project = state.active_project().expect("active project");
            assert_eq!(project.parts.len(), 1);
            assert_eq!(project.parts[0].name, "悬挂摆臂");
            assert_eq!(project.parts[0].description, PLACEHOLDER_PART_DESCRIPTION);
            assert!(project.parts[0].id.starts_with("part-"));
            assert_eq!(project.assemblies.len(), 1);
            assert_eq!(project.assemblies[0].name, "悬挂总成");
            assert_eq!(
                project.assemblies[0].description,
                PLACEHOLDER_ASSEMBLY_DESCRIPTION
            );
            assert!(project.assemblies[0].instances.is_empty());
            assert!(project.assemblies[0].constraints.is_empty());
            assert!(project.assemblies[0].id.starts_with("assembly-"));
            let anchor_ids: Vec<&str> = project.parts[0]
                .anchors
                .iter()
                .map(|anchor| anchor.id.as_str())
                .collect();
            assert_eq!(
                anchor_ids,
                vec!["top", "bottom", "axis-x", "axis-z", "origin"]
            );
            assert_eq!(project.parts[0].anchors[0].kind, AnchorKind::Face);
            assert_eq!(project.parts[0].anchors[0].direction, [0.0, 0.0, 1.0]);
            assert_eq!(project.parts[0].anchors[2].kind, AnchorKind::Axis);
        }

        let projects_before = state.projects().to_vec();
        let active_before = state.active_project_id().to_owned();
        let too_long_part = "零".repeat(MAX_PART_NAME_CHARS + 1);
        let too_long_assembly = "零".repeat(MAX_ASSEMBLY_NAME_CHARS + 1);

        assert_eq!(
            state.create_part("   ").unwrap_err(),
            CoreError::EmptyPartName
        );
        assert_eq!(
            state.create_part("bad\u{0007}part").unwrap_err(),
            CoreError::PartNameHasControlChars
        );
        assert_eq!(
            state.create_part(&too_long_part).unwrap_err(),
            CoreError::PartNameTooLong {
                max: MAX_PART_NAME_CHARS,
                actual: MAX_PART_NAME_CHARS + 1,
            }
        );
        assert_eq!(
            state.create_part("悬挂摆臂").unwrap_err(),
            CoreError::DuplicatePartName("悬挂摆臂".to_owned())
        );
        assert_eq!(
            state.create_part("  悬挂摆臂  ").unwrap_err(),
            CoreError::DuplicatePartName("悬挂摆臂".to_owned())
        );
        assert_eq!(
            state.create_assembly("").unwrap_err(),
            CoreError::EmptyAssemblyName
        );
        assert_eq!(
            state.create_assembly("bad\u{0007}assembly").unwrap_err(),
            CoreError::AssemblyNameHasControlChars
        );
        assert_eq!(
            state.create_assembly(&too_long_assembly).unwrap_err(),
            CoreError::AssemblyNameTooLong {
                max: MAX_ASSEMBLY_NAME_CHARS,
                actual: MAX_ASSEMBLY_NAME_CHARS + 1,
            }
        );
        assert_eq!(
            state.create_assembly("悬挂总成").unwrap_err(),
            CoreError::DuplicateAssemblyName("悬挂总成".to_owned())
        );
        assert_eq!(state.projects(), projects_before.as_slice());
        assert_eq!(state.active_project_id(), active_before);

        // A part and an assembly may share a name; the duplicate scope is the
        // kind within one project.
        state
            .create_part("悬挂总成")
            .expect("parts and assemblies have separate name spaces");
        // The same name is free in another project.
        state.switch_project(&seed_id).expect("seed project exists");
        state
            .create_part("悬挂摆臂")
            .expect("part names are scoped to a project");
        assert_eq!(
            state.create_part("底盘").unwrap_err(),
            CoreError::DuplicatePartName("底盘".to_owned())
        );
        assert_eq!(
            state.create_assembly("底盘总成").unwrap_err(),
            CoreError::DuplicateAssemblyName("底盘总成".to_owned())
        );

        // Ids only need to be unique inside one project; both projects start
        // their own counters at 1 and allocate the same serials independently.
        for project in state.projects() {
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
            assert_eq!(ids.len(), total, "ids must stay unique inside a project");
        }
        assert_eq!(
            state.projects()[0].parts[0].id,
            state.projects()[1].parts[0].id,
            "each project allocates from its own nextId"
        );
    }

    #[test]
    fn every_creation_error_leaves_the_state_untouched() {
        let mut state = CoreState::seeded();
        let projects_before = state.projects().to_vec();
        let active_before = state.active_project_id().to_owned();

        assert!(state.create_project("").is_err());
        assert!(state.create_part("").is_err());
        assert!(state.create_part("底盘").is_err());
        assert!(state.create_assembly("底盘总成").is_err());
        assert!(state.switch_project("missing").is_err());

        assert_eq!(state.projects(), projects_before.as_slice());
        assert_eq!(state.active_project_id(), active_before);

        // Failed attempts must not consume ids either: the next valid item gets
        // the immediate successor of the last seeded id (the seed consumes
        // part-0002..0006, assembly-0007, instance-0008..0012 and
        // constraint-0013).
        state.create_part("新增零件").expect("valid part");
        let ids: Vec<&str> = state
            .active_project()
            .expect("active")
            .parts
            .iter()
            .map(|part| part.id.as_str())
            .collect();
        assert_eq!(ids.last().copied(), Some("part-0013"));
    }

    #[test]
    fn error_codes_are_stable_and_errors_have_messages() {
        let cases: Vec<(CoreError, &str)> = vec![
            (CoreError::EmptyProjectName, "invalid_project_name"),
            (
                CoreError::ProjectNameHasControlChars,
                "invalid_project_name",
            ),
            (
                CoreError::ProjectNameTooLong {
                    max: MAX_PROJECT_NAME_CHARS,
                    actual: MAX_PROJECT_NAME_CHARS + 1,
                },
                "project_name_too_long",
            ),
            (
                CoreError::DuplicateProjectName("遥控车底盘".to_owned()),
                "duplicate_project_name",
            ),
            (
                CoreError::ProjectNotFound("missing".to_owned()),
                "project_not_found",
            ),
            (CoreError::EmptyPartName, "invalid_part_name"),
            (CoreError::PartNameHasControlChars, "invalid_part_name"),
            (
                CoreError::PartNameTooLong {
                    max: MAX_PART_NAME_CHARS,
                    actual: MAX_PART_NAME_CHARS + 1,
                },
                "part_name_too_long",
            ),
            (
                CoreError::DuplicatePartName("底盘".to_owned()),
                "duplicate_part_name",
            ),
            (CoreError::EmptyAssemblyName, "invalid_assembly_name"),
            (
                CoreError::AssemblyNameHasControlChars,
                "invalid_assembly_name",
            ),
            (
                CoreError::AssemblyNameTooLong {
                    max: MAX_ASSEMBLY_NAME_CHARS,
                    actual: MAX_ASSEMBLY_NAME_CHARS + 1,
                },
                "assembly_name_too_long",
            ),
            (
                CoreError::DuplicateAssemblyName("底盘总成".to_owned()),
                "duplicate_assembly_name",
            ),
            (
                CoreError::AssemblyNotFound("assembly-9999".to_owned()),
                "assembly_not_found",
            ),
            (
                CoreError::InstanceNotFound("instance-9999".to_owned()),
                "instance_not_found",
            ),
            (
                CoreError::PartNotFound("part-9999".to_owned()),
                "part_not_found",
            ),
            (
                CoreError::AnchorNotFound {
                    instance: "instance-9999".to_owned(),
                    anchor: "top".to_owned(),
                },
                "anchor_not_found",
            ),
            (
                CoreError::ConstraintNotFound("constraint-9999".to_owned()),
                "constraint_not_found",
            ),
            (
                CoreError::InvalidConstraint("锚点类型不匹配".to_owned()),
                "invalid_constraint",
            ),
            (
                CoreError::ConstraintConflict("约束形成环".to_owned()),
                "constraint_conflict",
            ),
            (
                CoreError::InvalidTransform("四元数为零".to_owned()),
                "invalid_transform",
            ),
            (
                CoreError::WorkspaceRead {
                    path: PathBuf::from("workspace.json"),
                    detail: "permission denied".to_owned(),
                },
                "workspace_read_failed",
            ),
            (
                CoreError::WorkspaceSave {
                    path: PathBuf::from("workspace.json"),
                    detail: "disk full".to_owned(),
                },
                "workspace_save_failed",
            ),
            (
                CoreError::WorkspaceBackup {
                    path: PathBuf::from("workspace.json"),
                    detail: "permission denied".to_owned(),
                },
                "workspace_backup_failed",
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code, "unexpected code for {error:?}");
            assert!(!error.to_string().is_empty());
        }
        assert!(CoreError::EmptyPartName.to_string().contains("零件"));
        assert!(CoreError::EmptyAssemblyName.to_string().contains("装配体"));
        assert!(CoreError::DuplicatePartName("底盘".to_owned())
            .to_string()
            .contains("底盘"));
        assert!(CoreError::DuplicateAssemblyName("底盘总成".to_owned())
            .to_string()
            .contains("底盘总成"));
    }

    #[test]
    fn ipc_shapes_use_camel_case_field_names() {
        let state = CoreState::seeded();
        let project = state.active_project().expect("seeded project");
        let value = serde_json::to_value(project).expect("project is serializable");
        assert!(value.get("id").is_some());
        assert_eq!(value["name"], "遥控车底盘");
        assert!(value["parts"].is_array());
        let assembly = &value["assemblies"][0];
        assert_eq!(assembly["name"], "底盘总成");
        assert!(assembly.get("partIds").is_none());
        assert!(assembly.get("part_ids").is_none());
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(1));

        let instance = &assembly["instances"][0];
        assert_eq!(instance["partId"], project.parts[0].id);
        assert_eq!(instance["fixed"], true);
        assert_eq!(
            instance["transform"]["translation"],
            serde_json::json!([0.0, 0.0, 0.0])
        );
        assert_eq!(
            instance["transform"]["rotation"],
            serde_json::json!([0.0, 0.0, 0.0, 1.0])
        );
        assert!(instance.get("part_id").is_none());

        let constraint = &assembly["constraints"][0];
        assert_eq!(constraint["kind"], "faceCoincident");
        assert_eq!(constraint["aInstanceId"], assembly["instances"][0]["id"]);
        assert_eq!(constraint["aAnchorId"], "top");
        assert_eq!(constraint["bInstanceId"], assembly["instances"][1]["id"]);
        assert_eq!(constraint["bAnchorId"], "bottom");
        assert_eq!(constraint["offset"], 0.0);
        assert!(constraint.get("a_instance_id").is_none());

        let part = &value["parts"][0];
        assert_eq!(part["anchors"][0]["id"], "top");
        assert_eq!(part["anchors"][0]["kind"], "face");
        assert_eq!(
            part["anchors"][0]["position"],
            serde_json::json!([0.0, 0.0, 4.0])
        );
        assert_eq!(
            part["anchors"][0]["direction"],
            serde_json::json!([0.0, 0.0, 1.0])
        );
        assert_eq!(part["anchors"][2]["kind"], "axis");
    }
}
