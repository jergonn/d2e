//! Sculta-backed geometry artifact pipeline for parts.
//!
//! A part owns `parts/<folder>/model.sculta`. Running it through the pinned
//! Sculta engine writes a staging GLB + PNG preview under the part's
//! `geometry/<folder>/` staging directory; only after the run produced exactly
//! one named, connected, watertight solid are the final `model.glb`,
//! `model.png` and versioned `geometry.json` replaced atomically. A failed or
//! invalid run keeps the previous artifacts and metadata untouched (the edited
//! script is already saved).
//!
//! [`Workspace`] resolves part folders and composes the file paths; the
//! blocking Sculta calls ([`run_sculta_generation`], [`run_part_export`]) are
//! free functions over an owned job so a host can run them on a blocking pool
//! without holding the workspace mutex.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use d2e_sculta::{
    EvalOptions, ExportFormat as ScultaExportFormat, PreviewView, Sculta, ScultaError,
    SCULTA_VERSION,
};
use serde::{Deserialize, Serialize};

use crate::workspace::{atomic_write, read_part_from_disk};
use crate::{sanitize_windows_name, CoreError, Workspace, PART_FILE_NAME, PROJECT_FILE_NAME};

/// Environment variable naming an explicit Sculta executable.
pub const SCULTA_BIN_ENV: &str = d2e_sculta::SCULTA_BIN_ENV;

/// Name of the Sculta recipe saved inside a part folder.
pub const PART_SCRIPT_FILE_NAME: &str = "model.sculta";

/// Project subdirectory that owns generated geometry artifacts.
pub const GEOMETRY_DIR_NAME: &str = "geometry";

/// Project subdirectory that receives exported artifacts (STL, 3MF, GLB, STEP,
/// delivery packages).
pub const EXPORTS_DIR_NAME: &str = "exports";

/// Host-owned, versioned metadata file inside `geometry/<folder>/`.
pub const GEOMETRY_METADATA_FILE_NAME: &str = "geometry.json";

/// Generated binary glTF file inside `geometry/<folder>/`.
pub const GEOMETRY_GLB_FILE_NAME: &str = "model.glb";

/// Generated studio preview PNG inside `geometry/<folder>/`.
pub const GEOMETRY_PREVIEW_FILE_NAME: &str = "model.png";

/// Version written into `geometry.json`.
pub const GEOMETRY_FORMAT_VERSION: u32 = 1;

/// Maximum accepted Sculta script size after trimming, in UTF-8 bytes.
pub const MAX_SCULTA_SCRIPT_BYTES: usize = 64 * 1024;

/// Maximum GLB size accepted by `read_part_glb`.
pub const MAX_GEOMETRY_GLB_BYTES: u64 = 64 * 1024 * 1024;

/// Edge length of the optional preview PNG passed to Sculta.
pub const SCULTA_PREVIEW_SIZE: u32 = 768;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

/// One generated, watertight part geometry as exposed to the UI snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartGeometryView {
    pub part_id: String,
    /// Project-relative path such as `geometry/<folder>/model.glb`.
    pub glb: String,
    /// Project-relative preview path, or `null` when no preview exists.
    pub preview: Option<String>,
    /// Project-relative recipe path such as `parts/<folder>/model.sculta`.
    pub script_path: String,
    pub watertight: bool,
    pub triangles: u64,
    pub vertices: u64,
    pub faces: u64,
    /// Volume in mm^3 when Sculta reported one.
    pub volume: Option<f64>,
    /// Bounding-box size `[x, y, z]` in mm when Sculta reported one.
    pub size: Option<[f64; 3]>,
    pub sculta_version: String,
    pub warnings: Vec<String>,
}

/// Versioned host-owned metadata written to `geometry/<folder>/geometry.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GeometryMetadata {
    pub format_version: u32,
    pub part_id: String,
    pub glb: String,
    pub preview: Option<String>,
    pub sculta_version: String,
    /// Stable content hash of the saved `model.sculta` (`fnv1a64:<hex>`).
    pub script_hash: String,
    pub watertight: bool,
    pub triangles: u64,
    pub vertices: u64,
    pub faces: u64,
    pub volume: Option<f64>,
    pub size: Option<[f64; 3]>,
    pub warnings: Vec<String>,
}

/// Authoritative on-disk paths for one part's script and geometry artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartGeometryTarget {
    pub project_id: String,
    pub part_id: String,
    pub part_name: String,
    pub part_folder: String,
    pub project_dir: PathBuf,
    pub part_dir: PathBuf,
    pub script_path: PathBuf,
    pub geometry_dir: PathBuf,
    pub metadata_path: PathBuf,
    pub glb_path: PathBuf,
    pub preview_path: PathBuf,
    /// `parts/<folder>/model.sculta` (POSIX separators).
    pub relative_script_path: String,
    /// `geometry/<folder>` (POSIX separators).
    pub relative_geometry_dir: String,
}

/// A validated, atomically saved script ready to be run (or exported).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartScriptJob {
    pub target: PartGeometryTarget,
    pub script: String,
    pub script_hash: String,
}

/// A validated export destination for the saved script of one part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartExportJob {
    pub target: PartGeometryTarget,
    pub format: GeometryExportFormat,
    pub output_path: PathBuf,
    pub relative_path: String,
}

/// Container formats offered for single-part and delivery exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryExportFormat {
    Step,
    Glb,
    Stl,
    ThreeMf,
    Pdf,
    Svg,
    Dxf,
}

impl GeometryExportFormat {
    /// Parse the wire format (`step`/`stp`, `glb`, `stl` or `3mf`),
    /// case-insensitively.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "step" | "stp" => Some(Self::Step),
            "glb" => Some(Self::Glb),
            "stl" => Some(Self::Stl),
            "3mf" => Some(Self::ThreeMf),
            "pdf" => Some(Self::Pdf),
            "svg" => Some(Self::Svg),
            "dxf" => Some(Self::Dxf),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Glb => "glb",
            Self::Stl => "stl",
            Self::ThreeMf => "3mf",
            Self::Pdf => "pdf",
            Self::Svg => "svg",
            Self::Dxf => "dxf",
        }
    }

    pub const fn extension(self) -> &'static str {
        self.as_str()
    }

    pub(crate) fn sculta_format(self) -> ScultaExportFormat {
        match self {
            Self::Step => ScultaExportFormat::Step,
            Self::Glb => ScultaExportFormat::Glb,
            Self::Stl => ScultaExportFormat::Stl,
            Self::ThreeMf => ScultaExportFormat::ThreeMf,
            Self::Pdf | Self::Svg | Self::Dxf => {
                unreachable!("drawing formats are exported through Sculta::draw")
            }
        }
    }

    /// Engineering-drawing formats use Sculta's `draw` command; the other
    /// variants use `eval --out`.
    pub(crate) const fn is_drawing(self) -> bool {
        matches!(self, Self::Pdf | Self::Svg | Self::Dxf)
    }

    pub(crate) const fn drawing_format(self) -> Option<d2e_sculta::DrawingFormat> {
        match self {
            Self::Pdf => Some(d2e_sculta::DrawingFormat::Pdf),
            Self::Svg => Some(d2e_sculta::DrawingFormat::Svg),
            Self::Dxf => Some(d2e_sculta::DrawingFormat::Dxf),
            _ => None,
        }
    }
}

/// Result of a verified export, serialized as
/// `{ format, path, relativePath, bytes }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeometryExport {
    pub format: String,
    /// Absolute path of the written export file.
    pub path: String,
    /// Project-relative path such as `exports/底盘.stl`.
    pub relative_path: String,
    pub bytes: u64,
}

/// Validated staging output of one successful Sculta generation.
///
/// The staging directory lives below the part's geometry folder and is
/// removed when this value is dropped. The final artifacts are only written
/// by [`Workspace::commit_part_geometry`].
#[derive(Debug)]
pub struct PreparedPartGeometry {
    pub target: PartGeometryTarget,
    pub solid_name: String,
    pub sculta_version: String,
    pub script_hash: String,
    pub watertight: bool,
    pub triangles: u64,
    pub vertices: u64,
    pub faces: u64,
    pub volume: Option<f64>,
    pub size: Option<[f64; 3]>,
    pub warnings: Vec<String>,
    staging_dir: PathBuf,
    staged_glb: PathBuf,
    staged_preview: PathBuf,
}

impl Drop for PreparedPartGeometry {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.staging_dir);
    }
}

/// Trim and validate a Sculta script: non-empty and at most 64 KiB.
fn validate_sculta_script(script: &str) -> Result<String, CoreError> {
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidScultaScript(
            "脚本内容不能为空。".to_owned(),
        ));
    }
    if trimmed.len() > MAX_SCULTA_SCRIPT_BYTES {
        return Err(CoreError::InvalidScultaScript(format!(
            "脚本过长（{} 字节，最多 {MAX_SCULTA_SCRIPT_BYTES} 字节）。",
            trimmed.len()
        )));
    }
    if trimmed.contains('\0') {
        return Err(CoreError::InvalidScultaScript(
            "脚本不能包含 NUL 字符。".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn hash_bytes(bytes: &[u8]) -> String {
    // FNV-1a 64-bit: deterministic change detection for `geometry.json`, not
    // a security boundary. No extra hashing dependency is needed.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

fn glb_bytes_valid(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        return false;
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let declared = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    version == 2 && declared as usize == bytes.len()
}

/// Verify an on-disk GLB header and that its declared length matches the file.
fn verify_glb_file(path: &Path) -> Option<u64> {
    let size = fs::metadata(path).ok().filter(|meta| meta.is_file())?.len();
    if size < 12 {
        return None;
    }
    let mut header = [0u8; 12];
    File::open(path).ok()?.read_exact(&mut header).ok()?;
    if &header[0..4] != b"glTF" {
        return None;
    }
    if u32::from_le_bytes([header[4], header[5], header[6], header[7]]) != 2 {
        return None;
    }
    if u64::from(u32::from_le_bytes([
        header[8], header[9], header[10], header[11],
    ])) != size
    {
        return None;
    }
    Some(size)
}

/// Rebuild a geometry view from the host-owned metadata and real files on
/// disk. Any malformed, stale or missing artifact yields `None` (and nothing
/// is deleted), so invalid metadata never appears in a snapshot.
fn geometry_view_for(target: &PartGeometryTarget) -> Option<PartGeometryView> {
    let bytes = fs::read(&target.metadata_path).ok()?;
    let meta: GeometryMetadata = serde_json::from_slice(&bytes).ok()?;
    if meta.format_version != GEOMETRY_FORMAT_VERSION
        || meta.part_id != target.part_id
        || !meta.watertight
    {
        return None;
    }
    if meta.glb != GEOMETRY_GLB_FILE_NAME {
        return None;
    }
    let has_preview = match meta.preview.as_deref() {
        None => false,
        Some(name) if name == GEOMETRY_PREVIEW_FILE_NAME => true,
        Some(_) => return None,
    };
    if meta.sculta_version.trim().is_empty()
        || meta.triangles == 0
        || meta.vertices == 0
        || meta.faces == 0
    {
        return None;
    }
    if let Some(volume) = meta.volume {
        if !volume.is_finite() || volume < 0.0 {
            return None;
        }
    }
    if let Some(size) = meta.size {
        if size.iter().any(|value| !value.is_finite() || *value < 0.0) {
            return None;
        }
    }
    verify_glb_file(&target.glb_path)?;
    let preview = if has_preview {
        let png_size = fs::metadata(&target.preview_path)
            .ok()
            .filter(|meta| meta.is_file())?
            .len();
        if png_size < PNG_SIGNATURE.len() as u64 {
            return None;
        }
        let mut signature = [0u8; 8];
        File::open(&target.preview_path)
            .ok()?
            .read_exact(&mut signature)
            .ok()?;
        if signature != PNG_SIGNATURE {
            return None;
        }
        Some(format!(
            "{}/{GEOMETRY_PREVIEW_FILE_NAME}",
            target.relative_geometry_dir
        ))
    } else {
        None
    };
    Some(PartGeometryView {
        part_id: target.part_id.clone(),
        glb: format!("{}/{GEOMETRY_GLB_FILE_NAME}", target.relative_geometry_dir),
        preview,
        script_path: target.relative_script_path.clone(),
        watertight: meta.watertight,
        triangles: meta.triangles,
        vertices: meta.vertices,
        faces: meta.faces,
        volume: meta.volume,
        size: meta.size,
        sculta_version: meta.sculta_version,
        warnings: meta.warnings,
    })
}

fn unique_staging_dir(geometry_dir: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let serial = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
    geometry_dir.join(format!(".staging-{}-{nanos}-{serial}", std::process::id()))
}

fn concise(message: &str) -> String {
    const MAX_CHARS: usize = 2000;
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return "Sculta 未提供错误信息。".to_owned();
    }
    if trimmed.chars().count() <= MAX_CHARS {
        return trimmed.to_owned();
    }
    let mut clipped: String = trimmed.chars().take(MAX_CHARS).collect();
    clipped.push('…');
    clipped
}

fn not_available(binary: &Path, detail: Option<String>) -> CoreError {
    let entry = match detail {
        Some(detail) => format!("{}（{detail}）", binary.display()),
        None => binary.display().to_string(),
    };
    CoreError::ScultaNotAvailable {
        checked: vec![entry],
    }
}

fn map_generation_error(error: &ScultaError, binary: &Path) -> CoreError {
    match error {
        ScultaError::BinaryNotConfigured | ScultaError::BinaryNotFound { .. } => {
            not_available(binary, None)
        }
        ScultaError::Spawn { .. } => not_available(binary, Some(error.to_string())),
        ScultaError::Evaluation {
            exit_code: Some(3),
            message,
            ..
        } => CoreError::ScultaInvalidGeometry(concise(message)),
        ScultaError::Evaluation { message, .. } => {
            CoreError::ScultaEvaluationFailed(concise(message))
        }
        ScultaError::Timeout { timeout, .. } => CoreError::ScultaEvaluationFailed(format!(
            "运行超时（{} 秒），已终止子进程。",
            timeout.as_secs()
        )),
        ScultaError::InvalidResponse { message, .. } => {
            CoreError::ScultaEvaluationFailed(format!("Sculta 输出无法解析：{}", concise(message)))
        }
        ScultaError::InvalidExport { message, .. } => CoreError::ScultaInvalidGeometry(format!(
            "Sculta 导出的几何文件无效：{}",
            concise(message)
        )),
        ScultaError::InvalidOptions(message) => {
            CoreError::ScultaEvaluationFailed(format!("Sculta 调用参数无效：{message}"))
        }
        ScultaError::RecipeNotFound(path) => {
            CoreError::ScultaEvaluationFailed(format!("找不到脚本文件“{}”。", path.display()))
        }
        ScultaError::Io { .. } => CoreError::ScultaEvaluationFailed(format!(
            "Sculta 运行前后的文件操作失败：{}",
            concise(&error.to_string())
        )),
    }
}

pub(crate) fn map_export_error(error: &ScultaError, binary: &Path) -> CoreError {
    match error {
        ScultaError::BinaryNotConfigured | ScultaError::BinaryNotFound { .. } => {
            not_available(binary, None)
        }
        ScultaError::Spawn { .. } => not_available(binary, Some(error.to_string())),
        ScultaError::Evaluation { message, .. } => CoreError::ExportFailed(concise(message)),
        other => CoreError::ExportFailed(concise(&other.to_string())),
    }
}

fn restore_file(path: &Path, previous: Option<&[u8]>) {
    match previous {
        Some(bytes) => {
            let _ = atomic_write(path, bytes);
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

/// Blocking generation step: run the pinned Sculta engine against the saved
/// script into a staging directory, require exactly one named connected
/// watertight solid, and return the staged artifacts. The final geometry view
/// is only published by [`Workspace::commit_part_geometry`].
pub fn run_sculta_generation(
    job: &PartScriptJob,
    binary: &Path,
) -> Result<PreparedPartGeometry, CoreError> {
    let staging_dir = unique_staging_dir(&job.target.geometry_dir);
    fs::create_dir_all(&staging_dir).map_err(|error| {
        CoreError::ScultaEvaluationFailed(format!(
            "无法创建 Sculta 临时输出目录“{}”：{error}",
            staging_dir.display()
        ))
    })?;
    let result = generate_in_staging(job, binary, &staging_dir);
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    result
}

fn generate_in_staging(
    job: &PartScriptJob,
    binary: &Path,
    staging_dir: &Path,
) -> Result<PreparedPartGeometry, CoreError> {
    let target = &job.target;
    let sculta = Sculta::new(binary);
    let options = EvalOptions::new(staging_dir, "model")
        .with_preview(PreviewView::Iso)
        .with_preview_size(SCULTA_PREVIEW_SIZE)
        .with_antialias(true);
    let report = sculta
        .eval(&target.script_path, &options)
        .map_err(|error| map_generation_error(&error, binary))?;

    if report.parts.len() != 1 {
        let names: Vec<&str> = report.parts.iter().map(|part| part.name.as_str()).collect();
        let listed = if names.is_empty() {
            "无".to_owned()
        } else {
            names.join("、")
        };
        return Err(CoreError::ScultaInvalidGeometry(format!(
            "脚本生成了 {} 个实体（{listed}），需要恰好 1 个命名实体。",
            report.parts.len()
        )));
    }
    let part = &report.parts[0];
    if part.name.trim().is_empty() {
        return Err(CoreError::ScultaInvalidGeometry(
            "实体名称为空，需要一个命名的单个实体。".to_owned(),
        ));
    }
    if !part.watertight {
        return Err(CoreError::ScultaInvalidGeometry(format!(
            "实体“{}”不是水密实体（watertight=false）。",
            part.name
        )));
    }
    if part.components != 1 {
        return Err(CoreError::ScultaInvalidGeometry(format!(
            "实体“{}”包含 {} 个不连通体，需要恰好 1 个单个实体。",
            part.name, part.components
        )));
    }
    if part.triangles == 0 || part.vertices == 0 || part.faces == 0 {
        return Err(CoreError::ScultaInvalidGeometry(format!(
            "实体“{}”没有任何三角面。",
            part.name
        )));
    }
    let volume = match part.volume {
        Some(value) if value.is_finite() && value >= 0.0 => Some(value),
        Some(_) => {
            return Err(CoreError::ScultaInvalidGeometry(format!(
                "实体“{}”的体积无效。",
                part.name
            )))
        }
        None => None,
    };
    let size = match part.size {
        Some(values)
            if values
                .iter()
                .all(|value| value.is_finite() && *value >= 0.0) =>
        {
            Some(values)
        }
        Some(_) => {
            return Err(CoreError::ScultaInvalidGeometry(format!(
                "实体“{}”的包围盒尺寸无效。",
                part.name
            )))
        }
        None => None,
    };
    let staged_preview = report
        .preview_path
        .clone()
        .ok_or_else(|| CoreError::ScultaEvaluationFailed("Sculta 未返回预览图路径。".to_owned()))?;
    Ok(PreparedPartGeometry {
        target: target.clone(),
        solid_name: part.name.clone(),
        sculta_version: SCULTA_VERSION.to_owned(),
        script_hash: job.script_hash.clone(),
        watertight: part.watertight,
        triangles: part.triangles,
        vertices: part.vertices,
        faces: part.faces,
        volume,
        size,
        warnings: report.warnings.clone(),
        staging_dir: staging_dir.to_path_buf(),
        staged_glb: report.glb_path.clone(),
        staged_preview,
    })
}

/// Blocking export step: run the pinned Sculta engine against the saved
/// script and write STL/3MF to the planned `exports/<safe name>.<ext>`.
pub fn run_part_export(job: &PartExportJob, binary: &Path) -> Result<GeometryExport, CoreError> {
    let exports_dir = job
        .output_path
        .parent()
        .ok_or_else(|| CoreError::ExportFailed("导出路径缺少目标目录。".to_owned()))?;
    fs::create_dir_all(exports_dir).map_err(|error| {
        CoreError::ExportFailed(format!(
            "无法创建导出目录“{}”：{error}",
            exports_dir.display()
        ))
    })?;
    let sculta = Sculta::new(binary);
    let output_path = if let Some(drawing_format) = job.format.drawing_format() {
        let sculta = sculta.with_timeout(std::time::Duration::from_secs(180));
        sculta
            .draw(
                &job.target.script_path,
                drawing_format,
                &job.output_path,
                false,
            )
            .map_err(|error| map_export_error(&error, binary))?;
        job.output_path.clone()
    } else {
        let report = sculta
            .export(
                &job.target.script_path,
                job.format.sculta_format(),
                &job.output_path,
            )
            .map_err(|error| map_export_error(&error, binary))?;
        report.output_path
    };
    let metadata = fs::metadata(&output_path).map_err(|error| {
        CoreError::ExportFailed(format!(
            "Sculta 未写出导出文件“{}”：{error}",
            output_path.display()
        ))
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(CoreError::ExportFailed(format!(
            "Sculta 写出的导出文件“{}”为空。",
            output_path.display()
        )));
    }
    let absolute = std::path::absolute(&output_path).unwrap_or(output_path);
    Ok(GeometryExport {
        format: job.format.as_str().to_owned(),
        path: absolute.to_string_lossy().into_owned(),
        relative_path: job.relative_path.clone(),
        bytes: metadata.len(),
    })
}

impl Workspace {
    /// Resolve the active project's real part folder by part id (scanning
    /// `parts/<folder>/part.json`, never by display name alone) and derive all
    /// script/geometry/export paths from it.
    pub fn resolve_part_geometry_target(
        &self,
        part_id: &str,
    ) -> Result<PartGeometryTarget, CoreError> {
        let project = self
            .active_project()
            .ok_or_else(|| CoreError::PartNotFound(part_id.to_owned()))?;
        if !project.parts.iter().any(|part| part.id == part_id) {
            return Err(CoreError::PartNotFound(part_id.to_owned()));
        }
        let project_id = self.active_project_id().to_owned();
        let project_dir = self.root().join(&project_id);
        if !project_dir.join(PROJECT_FILE_NAME).is_file() {
            return Err(CoreError::PartNotFound(part_id.to_owned()));
        }
        let parts_dir = project_dir.join("parts");
        let entries =
            fs::read_dir(&parts_dir).map_err(|_| CoreError::PartNotFound(part_id.to_owned()))?;
        let mut folders: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            folders.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            ));
        }
        folders.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        for (folder, part_dir) in folders {
            let Ok(disk_part) = read_part_from_disk(&part_dir.join(PART_FILE_NAME)) else {
                continue;
            };
            if disk_part.id != part_id {
                continue;
            }
            let geometry_dir = project_dir.join(GEOMETRY_DIR_NAME).join(&folder);
            let relative_script_path = format!("parts/{folder}/{PART_SCRIPT_FILE_NAME}");
            let relative_geometry_dir = format!("{GEOMETRY_DIR_NAME}/{folder}");
            return Ok(PartGeometryTarget {
                project_id: project_id.clone(),
                part_id: part_id.to_owned(),
                part_name: disk_part.name,
                part_folder: folder.clone(),
                project_dir: project_dir.clone(),
                part_dir,
                script_path: project_dir
                    .join("parts")
                    .join(&folder)
                    .join(PART_SCRIPT_FILE_NAME),
                geometry_dir: geometry_dir.clone(),
                metadata_path: geometry_dir.join(GEOMETRY_METADATA_FILE_NAME),
                glb_path: geometry_dir.join(GEOMETRY_GLB_FILE_NAME),
                preview_path: geometry_dir.join(GEOMETRY_PREVIEW_FILE_NAME),
                relative_script_path,
                relative_geometry_dir,
            });
        }
        Err(CoreError::PartNotFound(part_id.to_owned()))
    }

    /// Successful geometry views for the active project, rebuilt from disk on
    /// every call. Parts without valid metadata/artifacts are skipped without
    /// deleting anything; order follows the project's parts.
    pub fn part_geometries(&self) -> Vec<PartGeometryView> {
        let Some(project) = self.active_project() else {
            return Vec::new();
        };
        let mut views = Vec::new();
        for part in &project.parts {
            let Ok(target) = self.resolve_part_geometry_target(&part.id) else {
                continue;
            };
            if let Some(view) = geometry_view_for(&target) {
                views.push(view);
            }
        }
        views
    }

    /// Read the saved Sculta script of a part; `""` when none exists yet.
    pub fn load_part_script(&self, part_id: &str) -> Result<String, CoreError> {
        let target = self.resolve_part_geometry_target(part_id)?;
        match fs::read(&target.script_path) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
                CoreError::InvalidScultaScript(format!(
                    "零件“{}”的 Sculta 脚本不是有效的 UTF-8 文本。",
                    target.part_name
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(CoreError::InvalidScultaScript(format!(
                "无法读取零件“{}”的 Sculta 脚本：{error}",
                target.part_name
            ))),
        }
    }

    /// Validate and atomically save a part's script as
    /// `parts/<folder>/model.sculta` before any Sculta run. The returned job
    /// carries the trimmed text, its content hash and the resolved target.
    pub fn save_part_script(
        &mut self,
        part_id: &str,
        script: &str,
    ) -> Result<PartScriptJob, CoreError> {
        let target = self.resolve_part_geometry_target(part_id)?;
        let script = validate_sculta_script(script)?;
        let script_hash = hash_bytes(script.as_bytes());
        let before = self.capture_delta()?;
        atomic_write(&target.script_path, script.as_bytes())?;
        self.record_mutation(before)?;
        Ok(PartScriptJob {
            target,
            script,
            script_hash,
        })
    }

    /// Publish prepared geometry artifacts atomically: `model.glb`,
    /// `model.png` and `geometry.json` (last) under `geometry/<folder>/`.
    /// Requires the active project/part/script to be unchanged since the job
    /// was planned; otherwise the new run is rejected and the previous
    /// geometry stays intact. Returns the freshly rebuilt view.
    pub fn commit_part_geometry(
        &mut self,
        job: &PartScriptJob,
        prepared: PreparedPartGeometry,
    ) -> Result<PartGeometryView, CoreError> {
        if prepared.target != job.target || prepared.script_hash != job.script_hash {
            return Err(CoreError::ScultaEvaluationFailed(
                "Sculta 结果与当前脚本不一致，请重新运行。".to_owned(),
            ));
        }
        let current = self
            .resolve_part_geometry_target(&job.target.part_id)
            .map_err(|_| {
                CoreError::ScultaEvaluationFailed(
                    "活动项目或零件在生成期间发生变化，未应用本次几何结果。".to_owned(),
                )
            })?;
        if current != job.target || self.active_project_id() != job.target.project_id {
            return Err(CoreError::ScultaEvaluationFailed(
                "活动项目或零件目录在生成期间发生变化，未应用本次几何结果。".to_owned(),
            ));
        }
        let saved_script = fs::read(&job.target.script_path).map_err(|error| {
            CoreError::ScultaEvaluationFailed(format!("无法重新读取已保存的脚本：{error}"))
        })?;
        if hash_bytes(&saved_script) != job.script_hash {
            return Err(CoreError::ScultaEvaluationFailed(
                "脚本在生成期间被修改，未应用本次几何结果，请重新运行 Sculta。".to_owned(),
            ));
        }
        let glb_bytes = fs::read(&prepared.staged_glb).map_err(|error| {
            CoreError::ScultaInvalidGeometry(format!("无法读取 Sculta 输出的 GLB：{error}"))
        })?;
        let preview_bytes = fs::read(&prepared.staged_preview).map_err(|error| {
            CoreError::ScultaInvalidGeometry(format!("无法读取 Sculta 输出的预览图：{error}"))
        })?;
        if !glb_bytes_valid(&glb_bytes) {
            return Err(CoreError::ScultaInvalidGeometry(
                "Sculta 输出的 GLB 文件头无效。".to_owned(),
            ));
        }
        if !preview_bytes.starts_with(&PNG_SIGNATURE) {
            return Err(CoreError::ScultaInvalidGeometry(
                "Sculta 输出的预览图不是有效 PNG。".to_owned(),
            ));
        }

        let metadata = GeometryMetadata {
            format_version: GEOMETRY_FORMAT_VERSION,
            part_id: job.target.part_id.clone(),
            glb: GEOMETRY_GLB_FILE_NAME.to_owned(),
            preview: Some(GEOMETRY_PREVIEW_FILE_NAME.to_owned()),
            sculta_version: prepared.sculta_version.clone(),
            script_hash: job.script_hash.clone(),
            watertight: prepared.watertight,
            triangles: prepared.triangles,
            vertices: prepared.vertices,
            faces: prepared.faces,
            volume: prepared.volume,
            size: prepared.size,
            warnings: prepared.warnings.clone(),
        };
        let mut metadata_bytes = serde_json::to_vec_pretty(&metadata).map_err(|error| {
            CoreError::ScultaEvaluationFailed(format!("无法序列化几何元数据：{error}"))
        })?;
        metadata_bytes.push(b'\n');

        let before = self.capture_delta()?;
        let previous_glb = fs::read(&job.target.glb_path).ok();
        let previous_preview = fs::read(&job.target.preview_path).ok();
        let previous_metadata = fs::read(&job.target.metadata_path).ok();
        let write_result = (|| -> Result<(), CoreError> {
            atomic_write(&job.target.glb_path, &glb_bytes)?;
            atomic_write(&job.target.preview_path, &preview_bytes)?;
            atomic_write(&job.target.metadata_path, &metadata_bytes)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            restore_file(&job.target.glb_path, previous_glb.as_deref());
            restore_file(&job.target.preview_path, previous_preview.as_deref());
            restore_file(&job.target.metadata_path, previous_metadata.as_deref());
            return Err(error);
        }
        // Drops the staging directory; the published files are already in place.
        drop(prepared);
        self.record_mutation(before)?;
        geometry_view_for(&job.target).ok_or_else(|| {
            CoreError::ScultaInvalidGeometry("几何文件写入后无法从磁盘验证。".to_owned())
        })
    }

    /// Read the current geometry view's raw GLB bytes without launching
    /// Sculta. Missing/invalid metadata or files -> `part_geometry_not_found`;
    /// files over the 64 MiB read cap are rejected with the same typed code.
    pub fn read_part_glb(&self, part_id: &str) -> Result<Vec<u8>, CoreError> {
        let target = self.resolve_part_geometry_target(part_id)?;
        let missing = || {
            CoreError::PartGeometryNotFound(format!(
                "零件“{}”尚未生成有效几何，请先运行 Sculta。",
                target.part_name
            ))
        };
        geometry_view_for(&target).ok_or_else(missing)?;
        let size = fs::metadata(&target.glb_path).map_err(|_| missing())?.len();
        if size > MAX_GEOMETRY_GLB_BYTES {
            return Err(CoreError::PartGeometryNotFound(format!(
                "零件“{}”的 GLB 超过 64 MiB 读取上限。",
                target.part_name
            )));
        }
        let bytes = fs::read(&target.glb_path).map_err(|_| missing())?;
        if !glb_bytes_valid(&bytes) {
            return Err(missing());
        }
        Ok(bytes)
    }

    /// Plan an export of the saved script to
    /// `exports/<sanitized part name>.<ext>` without requiring `geometry.json`.
    /// Rejects unknown formats and parts without a saved script.
    pub fn plan_part_export(
        &self,
        part_id: &str,
        format: &str,
    ) -> Result<PartExportJob, CoreError> {
        self.plan_part_export_to(part_id, format, None)
    }

    /// Like [`Self::plan_part_export`], but optionally writes into a chosen
    /// destination folder instead of the project's `exports/` directory.
    /// `relative_path` is then just the file name.
    pub fn plan_part_export_to(
        &self,
        part_id: &str,
        format: &str,
        destination: Option<&Path>,
    ) -> Result<PartExportJob, CoreError> {
        let format = GeometryExportFormat::parse(format).ok_or_else(|| {
            CoreError::ExportFailed(format!(
                "不支持的导出格式“{format}”，支持 step、glb、stl、3mf、pdf、svg、dxf。"
            ))
        })?;
        let target = self.resolve_part_geometry_target(part_id)?;
        if !target.script_path.is_file() {
            return Err(CoreError::PartGeometryNotFound(format!(
                "零件“{}”尚未保存 model.sculta 脚本，无法导出。",
                target.part_name
            )));
        }
        let base = sanitize_windows_name(&target.part_name, "part");
        let file_name = format!("{base}.{}", format.extension());
        let (exports_dir, relative_path) = match destination {
            Some(dir) => (dir.to_path_buf(), file_name.clone()),
            None => (
                target.project_dir.join(EXPORTS_DIR_NAME),
                format!("{EXPORTS_DIR_NAME}/{file_name}"),
            ),
        };
        let output_path = exports_dir.join(&file_name);
        Ok(PartExportJob {
            target,
            format,
            output_path,
            relative_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "d2e-core-geometry-{label}-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn root(&self) -> PathBuf {
            self.path.join("projects")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn open_workspace(dir: &TempDir) -> Workspace {
        let (workspace, warning) = Workspace::open(
            dir.root(),
            dir.path.join("session.json"),
            dir.path.join("legacy-workspace.json"),
        )
        .expect("open temp workspace");
        assert!(warning.is_none(), "fresh temp workspace must not warn");
        workspace
    }

    fn bundled_sculta() -> Option<PathBuf> {
        let candidate =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tools/sculta/extracted/sculta.exe");
        candidate.is_file().then_some(candidate)
    }

    fn chassis_script() -> String {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sculta/chassis.sculta");
        fs::read_to_string(&path).expect("read chassis fixture")
    }

    fn generate(
        workspace: &mut Workspace,
        part_id: &str,
        script: &str,
        binary: &Path,
    ) -> Result<PartGeometryView, CoreError> {
        let job = workspace.save_part_script(part_id, script)?;
        let prepared = run_sculta_generation(&job, binary)?;
        workspace.commit_part_geometry(&job, prepared)
    }

    #[test]
    fn scripts_are_trimmed_validated_and_saved_and_missing_geometry_is_typed() {
        let dir = TempDir::new("scripts");
        let mut workspace = open_workspace(&dir);
        let part_id = "part-0001";

        assert_eq!(workspace.load_part_script(part_id).unwrap(), "");
        assert_eq!(
            workspace.load_part_script("part-9999").unwrap_err().code(),
            "part_not_found"
        );
        assert_eq!(
            workspace
                .resolve_part_geometry_target("part-9999")
                .unwrap_err()
                .code(),
            "part_not_found"
        );
        let missing = workspace.read_part_glb(part_id).unwrap_err();
        assert_eq!(missing.code(), "part_geometry_not_found");
        assert!(!missing.to_string().is_empty());
        assert!(workspace.part_geometries().is_empty());

        let blank = workspace.save_part_script(part_id, " \r\n\t ").unwrap_err();
        assert_eq!(blank.code(), "invalid_sculta_script");
        assert!(!workspace
            .resolve_part_geometry_target(part_id)
            .unwrap()
            .script_path
            .exists());
        let too_long = workspace
            .save_part_script(part_id, &"x".repeat(MAX_SCULTA_SCRIPT_BYTES + 1))
            .unwrap_err();
        assert_eq!(too_long.code(), "invalid_sculta_script");
        assert!(!workspace
            .resolve_part_geometry_target(part_id)
            .unwrap()
            .script_path
            .exists());

        let job = workspace
            .save_part_script(part_id, " \n units(\"mm\")\nblock = box(10, 10, 10)\n\n ")
            .expect("valid script saves");
        assert_eq!(job.script, "units(\"mm\")\nblock = box(10, 10, 10)");
        assert!(job.script_hash.starts_with("fnv1a64:"));
        assert_eq!(job.script_hash, hash_bytes(job.script.as_bytes()));
        assert_eq!(workspace.load_part_script(part_id).unwrap(), job.script);
        assert_eq!(
            fs::read(&job.target.script_path).unwrap(),
            job.script.as_bytes()
        );
        assert!(job
            .target
            .script_path
            .ends_with(Path::new("parts").join("底盘").join("model.sculta")));
        assert!(job.target.project_dir.ends_with("遥控车底盘"));

        // Unknown export formats and parts without a saved script are typed.
        let unknown = workspace.plan_part_export(part_id, "obj").unwrap_err();
        assert_eq!(unknown.code(), "export_failed");
        let no_script = workspace.plan_part_export("part-0002", "stl").unwrap_err();
        assert_eq!(no_script.code(), "part_geometry_not_found");
        let unknown_part = workspace.plan_part_export("part-9999", "stl").unwrap_err();
        assert_eq!(unknown_part.code(), "part_not_found");

        // A planned export against a missing binary reports the binary check.
        let job = workspace
            .plan_part_export(part_id, "stl")
            .expect("export planned");
        assert!(job
            .output_path
            .starts_with(job.target.project_dir.join("exports")));
        assert!(job
            .output_path
            .ends_with(Path::new("exports").join("底盘.stl")));
        let missing_binary = dir.path.join("no-such-sculta.exe");
        let error = run_part_export(&job, &missing_binary).unwrap_err();
        assert_eq!(error.code(), "sculta_not_available");
        assert!(error.to_string().contains("no-such-sculta.exe"));

        // Unknown part ids and missing geometry paths cannot escape the project.
        let view = workspace.part_geometries();
        assert!(view.is_empty(), "no successful run was committed");
    }

    #[test]
    fn chassis_generation_commits_artifacts_and_rebuilds_views_from_disk() {
        let Some(binary) = bundled_sculta() else {
            eprintln!("skipping core Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("chassis");
        let mut workspace = open_workspace(&dir);
        let part_id = "part-0001";
        let script = chassis_script();
        let job = workspace
            .save_part_script(part_id, &script)
            .expect("save script");
        let prepared = run_sculta_generation(&job, &binary).expect("Sculta evaluates fixture");
        let view = workspace
            .commit_part_geometry(&job, prepared)
            .expect("commit geometry");

        assert_eq!(view.part_id, part_id);
        assert_eq!(view.glb, "geometry/底盘/model.glb");
        assert_eq!(view.preview.as_deref(), Some("geometry/底盘/model.png"));
        assert_eq!(view.script_path, "parts/底盘/model.sculta");
        assert!(view.watertight);
        assert_eq!(view.triangles, 372);
        assert_eq!(view.vertices, 184);
        assert_eq!(view.faces, 280);
        assert_eq!(view.size, Some([96.0, 58.0, 4.0]));
        let volume = view.volume.expect("volume");
        assert!(
            (volume - 21_794.514_986_908_41).abs() < 0.01,
            "volume {volume}"
        );
        assert_eq!(view.sculta_version, "0.5.0");
        assert!(view.warnings.is_empty(), "warnings: {:?}", view.warnings);
        assert_eq!(workspace.part_geometries(), vec![view.clone()]);

        let project_dir = job.target.project_dir.clone();
        let geometry_dir = project_dir.join("geometry/底盘");
        let metadata_path = geometry_dir.join("geometry.json");
        let glb_path = geometry_dir.join("model.glb");
        let preview_path = geometry_dir.join("model.png");
        let metadata: GeometryMetadata =
            serde_json::from_slice(&fs::read(&metadata_path).unwrap()).expect("metadata parses");
        assert_eq!(metadata.format_version, GEOMETRY_FORMAT_VERSION);
        assert_eq!(metadata.part_id, part_id);
        assert_eq!(metadata.glb, "model.glb");
        assert_eq!(metadata.preview.as_deref(), Some("model.png"));
        assert_eq!(metadata.sculta_version, "0.5.0");
        assert_eq!(metadata.script_hash, job.script_hash);
        assert!(metadata.watertight);
        assert_eq!(metadata.triangles, 372);
        assert_eq!(metadata.vertices, 184);
        assert_eq!(metadata.faces, 280);
        assert_eq!(metadata.size, Some([96.0, 58.0, 4.0]));
        assert_eq!(metadata.volume, view.volume);

        let glb = fs::read(&glb_path).unwrap();
        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
            glb.len()
        );
        let preview = fs::read(&preview_path).unwrap();
        assert!(preview.starts_with(&PNG_SIGNATURE));
        assert_eq!(workspace.read_part_glb(part_id).unwrap(), glb);
        assert_eq!(
            fs::read(job.target.script_path.clone()).unwrap(),
            (script.trim()).as_bytes()
        );
        // Staging directories never survive a committed (or failed) run.
        let leftovers: Vec<String> = fs::read_dir(&geometry_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".staging-"))
            .collect();
        assert!(leftovers.is_empty(), "staging leftovers: {leftovers:?}");

        // A fresh workspace rebuilds the same view from disk only.
        drop(workspace);
        let reopened = open_workspace(&dir);
        assert_eq!(reopened.part_geometries(), vec![view.clone()]);

        // Corrupt or mismatched metadata is ignored without deleting files.
        let original_metadata = fs::read(&metadata_path).unwrap();
        fs::write(&metadata_path, b"{ not json").unwrap();
        assert!(reopened.part_geometries().is_empty());
        assert!(glb_path.is_file());
        assert!(preview_path.is_file());
        let escaped = String::from_utf8(original_metadata.clone())
            .unwrap()
            .replace("\"model.glb\"", "\"../model.glb\"");
        fs::write(&metadata_path, escaped.as_bytes()).unwrap();
        assert!(reopened.part_geometries().is_empty());
        let wrong_part = String::from_utf8(original_metadata.clone())
            .unwrap()
            .replace("\"part-0001\"", "\"part-0002\"");
        fs::write(&metadata_path, wrong_part.as_bytes()).unwrap();
        assert!(reopened.part_geometries().is_empty());
        fs::write(&metadata_path, &original_metadata).unwrap();
        assert_eq!(reopened.part_geometries(), vec![view]);
    }

    #[test]
    fn commit_rejects_a_job_after_a_project_switch_instead_of_redirecting_it() {
        let dir = TempDir::new("commit-switch");
        let mut workspace = open_workspace(&dir);
        let job = workspace
            .save_part_script("part-0001", one_box_script())
            .expect("save script in the seed project");
        assert_eq!(job.target.project_id, "遥控车底盘");

        // Stage header-valid Sculta output for the seed project's job.
        let staging_dir = job.target.geometry_dir.join(".staging-switch-test");
        fs::create_dir_all(&staging_dir).expect("create staging dir");
        let staged_glb = staging_dir.join("model.glb");
        let staged_preview = staging_dir.join("model.png");
        let mut glb = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&12u32.to_le_bytes());
        fs::write(&staged_glb, &glb).expect("write staged GLB");
        fs::write(&staged_preview, PNG_SIGNATURE).expect("write staged preview");
        let prepared = PreparedPartGeometry {
            target: job.target.clone(),
            solid_name: "block".to_owned(),
            sculta_version: "test".to_owned(),
            script_hash: job.script_hash.clone(),
            watertight: true,
            triangles: 12,
            vertices: 8,
            faces: 6,
            volume: Some(1.0),
            size: Some([1.0, 1.0, 1.0]),
            warnings: Vec::new(),
            staging_dir: staging_dir.clone(),
            staged_glb,
            staged_preview,
        };

        // A UI `switch_project`/`create_project` lands while Sculta would be
        // running and changes the active project.
        workspace
            .create_project("其他项目")
            .expect("create other project");
        assert_eq!(workspace.active_project_id(), "其他项目");

        // The commit validates the job's pinned target against the active
        // project and refuses; nothing is published in either project.
        let error = workspace
            .commit_part_geometry(&job, prepared)
            .expect_err("a switched active project must reject the commit");
        assert_eq!(error.code(), "sculta_evaluation_failed");
        assert!(!job.target.metadata_path.exists());
        assert!(!job.target.glb_path.exists());
        assert!(!job.target.preview_path.exists());
        assert!(
            !staging_dir.exists(),
            "the rejected staging output is dropped"
        );
        assert!(workspace.part_geometries().is_empty());
        assert!(!workspace
            .root()
            .join("其他项目")
            .join("geometry/底盘/model.glb")
            .exists());
    }

    #[test]
    fn failed_and_invalid_runs_keep_previous_geometry_and_script_is_saved() {
        let Some(binary) = bundled_sculta() else {
            eprintln!("skipping core Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("failure");
        let mut workspace = open_workspace(&dir);
        let part_id = "part-0001";
        let first = chassis_script();
        let view = generate(&mut workspace, part_id, &first, &binary).expect("first generation");
        let target = workspace.resolve_part_geometry_target(part_id).unwrap();
        let old_metadata = fs::read(&target.metadata_path).unwrap();
        let old_glb = fs::read(&target.glb_path).unwrap();
        let old_preview = fs::read(&target.preview_path).unwrap();

        // Two named entities: Sculta succeeds, the host rejects multi-solid output.
        let two_parts =
            "units(\"mm\")\na = extrude2d(rect2d(20, 10), 2)\nb = extrude2d(rect2d(10, 10), 4)\n";
        let job = workspace.save_part_script(part_id, two_parts).unwrap();
        let error = run_sculta_generation(&job, &binary).unwrap_err();
        assert_eq!(error.code(), "sculta_invalid_geometry");
        assert!(error.to_string().contains("2 个实体"));
        assert_eq!(
            fs::read(&target.script_path).unwrap(),
            job.script.as_bytes()
        );
        assert_eq!(fs::read(&target.metadata_path).unwrap(), old_metadata);
        assert_eq!(fs::read(&target.glb_path).unwrap(), old_glb);
        assert_eq!(fs::read(&target.preview_path).unwrap(), old_preview);
        assert_eq!(workspace.part_geometries(), vec![view.clone()]);

        // One named part made of two disjoint bodies is not a single solid.
        let disjoint =
            "units(\"mm\")\ntwo = box(10, 10, 10) | add(box(10, 10, 10, at=(30, 0, 0)))\n";
        let job = workspace.save_part_script(part_id, disjoint).unwrap();
        let error = run_sculta_generation(&job, &binary).unwrap_err();
        assert_eq!(error.code(), "sculta_invalid_geometry");
        assert!(error.to_string().contains("不连通"));
        assert_eq!(fs::read(&target.metadata_path).unwrap(), old_metadata);
        assert_eq!(workspace.part_geometries(), vec![view.clone()]);

        // A syntax error surfaces a concise Sculta compiler line and keeps old geometry.
        let broken = "units(\"mm\")\nblock = box(10, 10, 10";
        let job = workspace.save_part_script(part_id, broken).unwrap();
        let error = run_sculta_generation(&job, &binary).unwrap_err();
        assert_eq!(error.code(), "sculta_evaluation_failed");
        let message = error.to_string();
        assert!(
            message.contains("line") || message.contains("expected"),
            "message: {message}"
        );
        assert_eq!(fs::read(&target.script_path).unwrap(), broken.as_bytes());
        assert_eq!(fs::read(&target.metadata_path).unwrap(), old_metadata);
        assert_eq!(fs::read(&target.glb_path).unwrap(), old_glb);
        assert_eq!(fs::read(&target.preview_path).unwrap(), old_preview);
        assert_eq!(workspace.part_geometries(), vec![view]);

        // Missing binary is typed without touching previous artifacts.
        let job = workspace
            .save_part_script(part_id, one_box_script())
            .unwrap();
        let error = run_sculta_generation(&job, &dir.path.join("missing-sculta.exe")).unwrap_err();
        assert_eq!(error.code(), "sculta_not_available");
        assert_eq!(fs::read(&target.metadata_path).unwrap(), old_metadata);

        // A changed script regenerates and replaces metadata + artifacts.
        let prepared = run_sculta_generation(&job, &binary).expect("new script evaluates");
        // Stale commit: the saved script changed after this job was prepared.
        workspace
            .save_part_script(part_id, "units(\"mm\")\nnewer = box(12, 12, 6)\n")
            .unwrap();
        let stale = workspace
            .commit_part_geometry(&job, prepared)
            .expect_err("stale job must not publish");
        assert_eq!(stale.code(), "sculta_evaluation_failed");
        assert_eq!(fs::read(&target.metadata_path).unwrap(), old_metadata);
        assert_eq!(fs::read(&target.glb_path).unwrap(), old_glb);

        let new_view = generate(
            &mut workspace,
            part_id,
            "units(\"mm\")\nblock = box(20, 30, 5)\n",
            &binary,
        )
        .expect("regenerated geometry");
        assert_eq!(new_view.triangles, 12);
        assert_eq!(new_view.vertices, 8);
        assert_eq!(new_view.faces, 6);
        assert_eq!(new_view.size, Some([20.0, 30.0, 5.0]));
        assert!((new_view.volume.unwrap() - 3000.0).abs() < 0.001);
        assert_ne!(fs::read(&target.glb_path).unwrap(), old_glb);
        assert_ne!(fs::read(&target.metadata_path).unwrap(), old_metadata);
        let new_metadata: GeometryMetadata =
            serde_json::from_slice(&fs::read(&target.metadata_path).unwrap()).unwrap();
        assert_eq!(
            new_metadata.script_hash,
            hash_bytes(fs::read(&target.script_path).unwrap().as_slice())
        );
        assert_eq!(new_metadata.volume, Some(3000.0));
        assert_eq!(workspace.part_geometries(), vec![new_view]);
        assert_eq!(
            fs::read(&target.script_path).unwrap(),
            "units(\"mm\")\nblock = box(20, 30, 5)".as_bytes()
        );
    }

    fn one_box_script() -> &'static str {
        "units(\"mm\")\nblock = box(10, 20, 30)\n"
    }

    #[test]
    fn export_writes_models_and_drawings_from_the_saved_script_without_geometry_json() {
        let Some(binary) = bundled_sculta() else {
            eprintln!("skipping core Sculta test: .tools/sculta/extracted/sculta.exe missing");
            return;
        };
        let dir = TempDir::new("export");
        let mut workspace = open_workspace(&dir);
        let part_id = "part-0001";
        let job = workspace
            .save_part_script(part_id, one_box_script())
            .unwrap();
        assert!(
            !job.target.metadata_path.exists(),
            "no geometry generated yet"
        );

        for (format, ext) in [
            ("stl", "stl"),
            ("3mf", "3mf"),
            ("pdf", "pdf"),
            ("svg", "svg"),
            ("dxf", "dxf"),
        ] {
            let export_job = workspace
                .plan_part_export(part_id, format)
                .expect("plan export");
            assert_eq!(export_job.format.as_str(), format);
            assert_eq!(
                export_job
                    .output_path
                    .extension()
                    .and_then(|value| value.to_str()),
                Some(ext)
            );
            assert_eq!(
                export_job
                    .output_path
                    .file_name()
                    .unwrap()
                    .to_string_lossy(),
                format!("底盘.{ext}")
            );
            assert_eq!(export_job.relative_path, format!("exports/底盘.{ext}"));
            assert!(export_job
                .output_path
                .starts_with(job.target.project_dir.join("exports")));
            let exported = run_part_export(&export_job, &binary).expect("export succeeds");
            assert_eq!(exported.format, format);
            assert_eq!(exported.relative_path, export_job.relative_path);
            assert_eq!(exported.bytes, fs::metadata(&exported.path).unwrap().len());
            assert!(exported.bytes > 0);
            assert!(Path::new(&exported.path).is_absolute());
            assert_eq!(
                PathBuf::from(exported.path.as_str()),
                std::path::absolute(&export_job.output_path).unwrap()
            );
            let bytes = fs::read(&exported.path).unwrap();
            assert_eq!(bytes.len() as u64, exported.bytes);
            if format == "3mf" {
                assert_eq!(&bytes[0..4], b"PK\x03\x04", "3MF is a zip container");
            } else if format == "pdf" {
                assert_eq!(&bytes[0..5], b"%PDF-", "PDF drawing signature");
            } else if format == "svg" {
                assert!(
                    String::from_utf8_lossy(&bytes).contains("<svg"),
                    "SVG drawing root"
                );
            } else if format == "dxf" {
                assert!(
                    String::from_utf8_lossy(&bytes).contains("SECTION"),
                    "DXF drawing sections"
                );
            }
            let json = serde_json::to_value(&exported).unwrap();
            assert_eq!(json["format"], format);
            assert_eq!(json["relativePath"], format!("exports/底盘.{format}"));
            assert_eq!(json["bytes"], exported.bytes);
            assert!(json["path"].is_string());
        }
        assert!(
            !job.target.metadata_path.exists(),
            "exporting must not require or create geometry.json"
        );

        // The export base name is sanitized and can never escape `exports/`.
        workspace
            .create_part("底/盘:测*试?")
            .expect("create odd part");
        let odd_id = workspace
            .active_project()
            .unwrap()
            .parts
            .iter()
            .find(|part| part.name == "底/盘:测*试?")
            .unwrap()
            .id
            .clone();
        workspace
            .save_part_script(&odd_id, one_box_script())
            .unwrap();
        let odd_job = workspace
            .plan_part_export(&odd_id, "stl")
            .expect("plan odd export");
        assert!(odd_job
            .output_path
            .starts_with(odd_job.target.project_dir.join("exports")));
        assert_eq!(
            odd_job.output_path.parent().unwrap(),
            odd_job.target.project_dir.join("exports").as_path()
        );
        let name = odd_job.output_path.file_name().unwrap().to_string_lossy();
        assert!(name.ends_with(".stl"));
        assert!(!name.contains('/') && !name.contains('\\'), "name: {name}");
        assert_eq!(odd_job.relative_path, format!("exports/{}", name));
        let exported = run_part_export(&odd_job, &binary).expect("odd export succeeds");
        assert!(exported.bytes > 0);
    }

    #[test]
    fn error_codes_are_stable_and_messages_are_chinese() {
        let cases: Vec<(CoreError, &str)> = vec![
            (
                CoreError::ScultaNotAvailable {
                    checked: vec!["C:/missing/sculta.exe".to_owned()],
                },
                "sculta_not_available",
            ),
            (
                CoreError::ScultaEvaluationFailed("line 2: expected ')'".to_owned()),
                "sculta_evaluation_failed",
            ),
            (
                CoreError::ScultaInvalidGeometry("非水密".to_owned()),
                "sculta_invalid_geometry",
            ),
            (
                CoreError::PartGeometryNotFound("尚未生成".to_owned()),
                "part_geometry_not_found",
            ),
            (
                CoreError::InvalidScultaScript("脚本为空".to_owned()),
                "invalid_sculta_script",
            ),
            (
                CoreError::ExportFailed("不支持".to_owned()),
                "export_failed",
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code);
            let message = error.to_string();
            assert!(!message.is_empty());
            assert!(
                message
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "message should be Chinese: {message}"
            );
        }
        let unavailable = CoreError::ScultaNotAvailable {
            checked: vec!["C:/missing/sculta.exe".to_owned()],
        }
        .to_string();
        assert!(unavailable.contains("C:/missing/sculta.exe"));
    }
}
