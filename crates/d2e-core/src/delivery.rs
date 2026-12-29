//! Project delivery packages.
//!
//! A delivery package is a single ZIP under `exports/` containing the formats
//! selected in the workbench:
//! - every part in every selected format (STEP, GLB, STL, 3MF);
//! - for STEP and GLB, one placed assembly file per assembly, generated from
//!   the parts' already validated GLB geometry and rigid instance transforms;
//! - a generated Chinese README describing the package.
//!
//! The ZIP writer is intentionally self-contained (deflate + CRC32 + central
//! directory) so packaging has no platform-specific shell dependency.

use std::collections::HashMap;
use std::fmt::Write as FmtWrite;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use d2e_sculta::Sculta;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use serde::{Deserialize, Serialize};

use crate::geometry::{
    map_export_error, GeometryExportFormat, PartGeometryTarget, EXPORTS_DIR_NAME,
    PART_SCRIPT_FILE_NAME,
};
use crate::{sanitize_windows_name, CoreError, Transform, Workspace};

const EXPORT_TIMEOUT_SECS: u64 = 300;
const EXPORT_TEMP_PREFIX: &str = ".d2e-export-stage-";
const README_NAME: &str = "README_交付说明.md";

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// One successfully written file inside a delivery package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectExportFile {
    /// Path inside the package folder (POSIX separators), e.g.
    /// `STEP/装配体/01_旋风冲锋整车.step`.
    pub path: String,
    /// `step`, `glb`, `stl`, `3mf`, or `md` for the generated README.
    pub format: String,
    /// `part`, `assembly`, or `readme`.
    pub kind: String,
    pub bytes: u64,
}

/// Result of a project delivery export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectExportResult {
    /// Absolute path of the generated ZIP.
    pub path: String,
    /// Project-relative path such as `exports/旋风冲锋_交付包_STEP-GLB.zip`.
    pub relative_path: String,
    pub bytes: u64,
    /// Top-level folder inside the ZIP.
    pub package_folder: String,
    pub formats: Vec<String>,
    pub files: Vec<ProjectExportFile>,
}

#[derive(Debug, Clone)]
pub struct ProjectPartExportJob {
    pub index: usize,
    pub name: String,
    pub file_stem: String,
    pub target: PartGeometryTarget,
    pub triangles: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ProjectAssemblyInstanceJob {
    pub part_index: usize,
    pub transform: Transform,
}

#[derive(Debug, Clone)]
pub struct ProjectAssemblyExportJob {
    pub index: usize,
    pub name: String,
    pub file_stem: String,
    pub instances: Vec<ProjectAssemblyInstanceJob>,
}

/// Validated, self-contained plan for one delivery export. It owns absolute
/// paths, so the blocking Sculta work cannot be redirected by a project switch.
#[derive(Debug, Clone)]
pub struct ProjectExportJob {
    pub project_id: String,
    pub project_name: String,
    pub project_dir: PathBuf,
    pub exports_dir: PathBuf,
    pub zip_path: PathBuf,
    pub zip_relative_path: String,
    pub package_folder: String,
    pub formats: Vec<GeometryExportFormat>,
    pub parts: Vec<ProjectPartExportJob>,
    pub assemblies: Vec<ProjectAssemblyExportJob>,
}

impl GeometryExportFormat {
    fn section(self) -> &'static str {
        match self {
            Self::Step => "STEP",
            Self::Glb => "GLB",
            Self::Stl => "STL",
            Self::ThreeMf => "3MF",
            Self::Pdf => "PDF",
            Self::Svg => "SVG",
            Self::Dxf => "DXF",
        }
    }

    fn has_assembly_file(self) -> bool {
        matches!(self, Self::Step | Self::Glb)
    }
}

impl Workspace {
    /// Validate and plan one project delivery package for the active project.
    /// Nothing is generated here; the returned plan is executed off-lock by
    /// [`run_project_export`].
    pub fn plan_project_export(
        &self,
        requested_formats: &[String],
    ) -> Result<ProjectExportJob, CoreError> {
        self.plan_project_export_to(requested_formats, None)
    }

    /// Like [`Self::plan_project_export`], but optionally writes the ZIP into
    /// a chosen destination folder instead of the project's `exports/`
    /// directory. `zip_relative_path` is then just the archive file name.
    pub fn plan_project_export_to(
        &self,
        requested_formats: &[String],
        destination: Option<&Path>,
    ) -> Result<ProjectExportJob, CoreError> {
        let mut formats = Vec::new();
        for raw in requested_formats {
            let format = GeometryExportFormat::parse(raw).ok_or_else(|| {
                CoreError::ExportFailed(format!(
                    "不支持的导出格式“{raw}”，支持 step、glb、stl、3mf、pdf、svg、dxf。"
                ))
            })?;
            if !formats.contains(&format) {
                formats.push(format);
            }
        }
        formats.sort_by_key(|format| match format {
            GeometryExportFormat::Step => 0,
            GeometryExportFormat::Glb => 1,
            GeometryExportFormat::Stl => 2,
            GeometryExportFormat::ThreeMf => 3,
            GeometryExportFormat::Pdf => 4,
            GeometryExportFormat::Svg => 5,
            GeometryExportFormat::Dxf => 6,
        });
        if formats.is_empty() {
            return Err(CoreError::ExportFailed(
                "请至少选择一种要导出的格式（STEP、GLB、STL、3MF、PDF、SVG 或 DXF）。".to_owned(),
            ));
        }

        let project = self.active_project().ok_or_else(|| {
            CoreError::ExportFailed("当前没有活动项目，无法导出交付包。".to_owned())
        })?;
        if project.parts.is_empty() {
            return Err(CoreError::ExportFailed(
                "当前项目还没有零件，请先创建零件并生成几何。".to_owned(),
            ));
        }

        let mut missing_scripts = Vec::new();
        let mut parts = Vec::with_capacity(project.parts.len());
        for (index, part) in project.parts.iter().enumerate() {
            let target = self.resolve_part_geometry_target(&part.id)?;
            if !target.script_path.is_file() {
                missing_scripts.push(part.name.clone());
            }
            let file_stem = format!(
                "{:02}_{}",
                index + 1,
                sanitize_windows_name(&part.name, "part")
            );
            parts.push(ProjectPartExportJob {
                index,
                name: part.name.clone(),
                file_stem,
                target,
                triangles: None,
            });
        }
        if !missing_scripts.is_empty() {
            return Err(CoreError::ExportFailed(format!(
                "以下零件尚未保存 {PART_SCRIPT_FILE_NAME}，无法导出：{}。请先在建模页运行 Sculta 保存脚本。",
                missing_scripts.join("、")
            )));
        }

        let geometry_triangles: HashMap<String, u64> = self
            .part_geometries()
            .into_iter()
            .map(|view| (view.part_id, view.triangles))
            .collect();
        for part in &mut parts {
            part.triangles = geometry_triangles.get(&part.target.part_id).copied();
        }

        let needs_assemblies = formats
            .iter()
            .copied()
            .any(|format| format.has_assembly_file() || format.is_drawing());
        let mut assemblies = Vec::new();
        if needs_assemblies {
            if project.assemblies.is_empty() {
                return Err(CoreError::ExportFailed(
                    "当前项目没有装配体，无法导出工程图或装配 STEP / GLB；请先创建装配体并添加实例。"
                        .to_owned(),
                ));
            }
            let part_indices: HashMap<&str, usize> = parts
                .iter()
                .map(|part| (part.target.part_id.as_str(), part.index))
                .collect();
            let part_names: HashMap<&str, &str> = parts
                .iter()
                .map(|part| (part.target.part_id.as_str(), part.name.as_str()))
                .collect();
            for (assembly_index, assembly) in project.assemblies.iter().enumerate() {
                if assembly.instances.is_empty() {
                    return Err(CoreError::ExportFailed(format!(
                        "装配体“{}”没有任何实例，无法导出装配图、STEP 或 GLB。请先添加零件实例。",
                        assembly.name
                    )));
                }
                let mut missing_geometry = Vec::new();
                let mut instances = Vec::with_capacity(assembly.instances.len());
                for instance in &assembly.instances {
                    let Some(&part_index) = part_indices.get(instance.part_id.as_str()) else {
                        return Err(CoreError::ExportFailed(format!(
                            "装配体“{}”的实例“{}”引用了不存在的零件 {}。",
                            assembly.name, instance.name, instance.part_id
                        )));
                    };
                    if !geometry_triangles.contains_key(&instance.part_id) {
                        let part_name = part_names
                            .get(instance.part_id.as_str())
                            .copied()
                            .unwrap_or("未知零件");
                        missing_geometry.push(format!("{}（实例“{}”）", part_name, instance.name));
                    }
                    instances.push(ProjectAssemblyInstanceJob {
                        part_index,
                        transform: instance.transform.clone(),
                    });
                }
                if !missing_geometry.is_empty() {
                    return Err(CoreError::ExportFailed(format!(
                        "装配体“{}”中的以下实例尚未生成有效几何，无法生成装配图、STEP 或 GLB：{}。请先在建模页运行 Sculta。",
                        assembly.name,
                        missing_geometry.join("、")
                    )));
                }
                assemblies.push(ProjectAssemblyExportJob {
                    index: assembly_index,
                    name: assembly.name.clone(),
                    file_stem: format!(
                        "{:02}_{}",
                        assembly_index + 1,
                        sanitize_windows_name(&assembly.name, "assembly")
                    ),
                    instances,
                });
            }
        }

        let project_id = self.active_project_id().to_owned();
        let project_dir = self.root().join(&project_id);
        let safe_project = sanitize_windows_name(&project.name, "project");
        let package_folder = format!("{safe_project}_交付包");
        let tags: Vec<&str> = formats.iter().map(|format| format.section()).collect();
        let zip_file_name = format!("{}_交付包_{}.zip", safe_project, tags.join("-"));
        let (exports_dir, zip_relative_path) = match destination {
            Some(dir) => (dir.to_path_buf(), zip_file_name.clone()),
            None => (
                project_dir.join(EXPORTS_DIR_NAME),
                format!("{EXPORTS_DIR_NAME}/{zip_file_name}"),
            ),
        };
        let zip_path = exports_dir.join(&zip_file_name);

        Ok(ProjectExportJob {
            project_id,
            project_name: project.name.clone(),
            project_dir,
            exports_dir,
            zip_path,
            zip_relative_path,
            package_folder,
            formats,
            parts,
            assemblies,
        })
    }
}

struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    fn create(exports_dir: &Path) -> Result<Self, CoreError> {
        fs::create_dir_all(exports_dir).map_err(|error| {
            CoreError::ExportFailed(format!(
                "无法创建导出目录“{}”：{error}",
                exports_dir.display()
            ))
        })?;
        for _ in 0..16 {
            let serial = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = exports_dir.join(format!(
                "{EXPORT_TEMP_PREFIX}{}-{nanos}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(CoreError::ExportFailed(format!(
                        "无法创建导出暂存目录“{}”：{error}",
                        path.display()
                    )));
                }
            }
        }
        Err(CoreError::ExportFailed(
            "无法创建唯一的导出暂存目录，请稍后重试。".to_owned(),
        ))
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug)]
struct GeneratedAsset {
    source: PathBuf,
    archive_rel: String,
    format: &'static str,
    kind: &'static str,
    bytes: u64,
}

fn export_error(context: impl AsRef<str>, error: impl std::fmt::Display) -> CoreError {
    CoreError::ExportFailed(format!("{}：{error}", context.as_ref()))
}

/// Execute a planned delivery export. This runs Sculta on every requested
/// part/format, builds placed assembly files from saved GLBs, writes the README
/// and packages everything into one ZIP.
pub fn run_project_export(
    job: &ProjectExportJob,
    binary: &Path,
) -> Result<ProjectExportResult, CoreError> {
    let staging = StagingDir::create(&job.exports_dir)?;
    let sculta = Sculta::new(binary).with_timeout(Duration::from_secs(EXPORT_TIMEOUT_SECS));
    let mut assets: Vec<GeneratedAsset> = Vec::new();

    for &format in &job.formats {
        if format.is_drawing() {
            for assembly in &job.assemblies {
                let extension = format.extension();
                let rel = format!(
                    "DRAWING/{}/装配体/{}.{extension}",
                    format.section(),
                    assembly.file_stem
                );
                let output = staging.path.join(&rel);
                let scene_path = staging.path.join(format!(
                    "assembly_{:02}_drawing_source.sculta",
                    assembly.index + 1
                ));
                let source = build_assembly_scene(job, assembly, &scene_path)?;
                let context = format!(
                    "生成装配体“{}”的 {} 工程图失败",
                    assembly.name,
                    format.as_str().to_uppercase()
                );
                sculta
                    .draw_scene_with_import_root(
                        &source,
                        format
                            .drawing_format()
                            .expect("drawing format must map to Sculta::draw"),
                        &output,
                        false,
                        &job.project_dir,
                    )
                    .map_err(|error| {
                        let mapped = map_export_error(&error, binary);
                        match mapped {
                            CoreError::ExportFailed(message) => {
                                CoreError::ExportFailed(format!("{context}：{message}"))
                            }
                            other => other,
                        }
                    })?;
                let bytes = fs::metadata(&output)
                    .map_err(|error| export_error(format!("无法读取 {}", output.display()), error))?
                    .len();
                assets.push(GeneratedAsset {
                    source: output,
                    archive_rel: rel,
                    format: format.as_str(),
                    kind: "drawing",
                    bytes,
                });
            }
            continue;
        }

        for part in &job.parts {
            let rel = part_archive_path(part, format);
            let output = staging.path.join(&rel);
            let context = format!(
                "导出零件“{}”为 {} 失败",
                part.name,
                format.as_str().to_uppercase()
            );
            sculta
                .export(&part.target.script_path, format.sculta_format(), &output)
                .map_err(|error| {
                    let mapped = map_export_error(&error, binary);
                    match mapped {
                        CoreError::ExportFailed(message) => {
                            CoreError::ExportFailed(format!("{context}：{message}"))
                        }
                        other => other,
                    }
                })?;
            let bytes = fs::metadata(&output)
                .map_err(|error| export_error(format!("无法读取 {}", output.display()), error))?
                .len();
            assets.push(GeneratedAsset {
                source: output,
                archive_rel: rel,
                format: format.as_str(),
                kind: "part",
                bytes,
            });
        }

        if format.has_assembly_file() {
            for assembly in &job.assemblies {
                let extension = format.extension();
                let dir = if matches!(format, GeometryExportFormat::Step) {
                    "STEP/装配体"
                } else {
                    "GLB/装配体"
                };
                let rel = format!("{dir}/{}.{extension}", assembly.file_stem);
                let output = staging.path.join(&rel);
                let scene_path = staging
                    .path
                    .join(format!("assembly_{:02}_source.sculta", assembly.index + 1));
                let source = build_assembly_scene(job, assembly, &scene_path)?;
                let context = format!(
                    "生成装配体“{}”的 {} 文件失败",
                    assembly.name,
                    format.as_str().to_uppercase()
                );
                sculta
                    .export_scene_with_import_root(
                        &source,
                        format.sculta_format(),
                        &output,
                        &job.project_dir,
                    )
                    .map_err(|error| {
                        let mapped = map_export_error(&error, binary);
                        match mapped {
                            CoreError::ExportFailed(message) => {
                                CoreError::ExportFailed(format!("{context}：{message}"))
                            }
                            other => other,
                        }
                    })?;
                let bytes = fs::metadata(&output)
                    .map_err(|error| export_error(format!("无法读取 {}", output.display()), error))?
                    .len();
                assets.push(GeneratedAsset {
                    source: output,
                    archive_rel: rel,
                    format: format.as_str(),
                    kind: "assembly",
                    bytes,
                });
            }
        }
    }

    let readme = build_readme(job, &assets);
    let readme_path = staging.path.join(README_NAME);
    fs::write(&readme_path, readme.as_bytes())
        .map_err(|error| export_error(format!("无法写入 {}", readme_path.display()), error))?;
    let readme_bytes = readme.as_bytes().len() as u64;

    let archive_tmp = staging.path.join("bundle.zip");
    let mut zip = ZipWriter::create(&archive_tmp)?;
    zip.add_file(
        &readme_path,
        &format!("{}/{README_NAME}", job.package_folder),
    )?;
    for asset in &assets {
        zip.add_file(
            &asset.source,
            &format!("{}/{}", job.package_folder, asset.archive_rel),
        )?;
    }
    zip.finish()?;

    let zip_bytes = fs::metadata(&archive_tmp)
        .map_err(|error| export_error(format!("无法读取 {}", archive_tmp.display()), error))?
        .len();
    if zip_bytes == 0 {
        return Err(CoreError::ExportFailed(
            "生成的交付包为空，导出已取消。".to_owned(),
        ));
    }
    if job.zip_path.exists() {
        fs::remove_file(&job.zip_path).map_err(|error| {
            export_error(
                format!("无法替换旧的导出文件“{}”", job.zip_path.display()),
                error,
            )
        })?;
    }
    fs::rename(&archive_tmp, &job.zip_path).map_err(|error| {
        export_error(
            format!("无法写入导出文件“{}”", job.zip_path.display()),
            error,
        )
    })?;

    let mut files = Vec::with_capacity(assets.len() + 1);
    files.push(ProjectExportFile {
        path: README_NAME.to_owned(),
        format: "md".to_owned(),
        kind: "readme".to_owned(),
        bytes: readme_bytes,
    });
    files.extend(assets.iter().map(|asset| ProjectExportFile {
        path: asset.archive_rel.clone(),
        format: asset.format.to_owned(),
        kind: asset.kind.to_owned(),
        bytes: asset.bytes,
    }));
    let absolute = std::path::absolute(&job.zip_path).unwrap_or_else(|_| job.zip_path.clone());
    Ok(ProjectExportResult {
        path: absolute.to_string_lossy().into_owned(),
        relative_path: job.zip_relative_path.clone(),
        bytes: zip_bytes,
        package_folder: job.package_folder.clone(),
        formats: job
            .formats
            .iter()
            .map(|format| format.as_str().to_owned())
            .collect(),
        files,
    })
}

fn part_archive_path(part: &ProjectPartExportJob, format: GeometryExportFormat) -> String {
    let extension = format.extension();
    match format {
        GeometryExportFormat::Step => format!("STEP/零件/{}.{extension}", part.file_stem),
        GeometryExportFormat::Glb => format!("GLB/零件/{}.{extension}", part.file_stem),
        GeometryExportFormat::Stl => format!("STL/{}.{extension}", part.file_stem),
        GeometryExportFormat::ThreeMf => format!("3MF/{}.{extension}", part.file_stem),
        GeometryExportFormat::Pdf | GeometryExportFormat::Svg | GeometryExportFormat::Dxf => {
            unreachable!("drawing formats are exported per assembly, not per part")
        }
    }
}

fn escape_sculta_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' | '\r' | '\t' => escaped.push(' '),
            other => escaped.push(other),
        }
    }
    escaped
}

fn clean_number(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    if value.abs() < 5e-10 {
        0.0
    } else {
        value
    }
}

fn build_assembly_scene(
    job: &ProjectExportJob,
    assembly: &ProjectAssemblyExportJob,
    scene_path: &Path,
) -> Result<PathBuf, CoreError> {
    let mut prototypes: Vec<usize> = Vec::new();
    for instance in &assembly.instances {
        if !prototypes.contains(&instance.part_index) {
            prototypes.push(instance.part_index);
        }
    }
    let mut source = String::from("units(\"mm\")\n");
    for part_index in &prototypes {
        let part = job.parts.get(*part_index).ok_or_else(|| {
            CoreError::ExportFailed(format!("装配体引用了无效的零件序号 {part_index}。"))
        })?;
        let glb = part.target.glb_path.to_string_lossy().replace('\\', "/");
        let _ = writeln!(
            source,
            "_p{:03} = load(\"{}\", union=true)",
            part_index,
            escape_sculta_string(&glb)
        );
    }
    for (instance_number, instance) in assembly.instances.iter().enumerate() {
        let euler = quaternion_to_euler_xyz(instance.transform.rotation);
        let t = instance.transform.translation;
        let _ = writeln!(
            source,
            "inst(_p{:03}, at=[({:.6}, {:.6}, {:.6})], rot=[({:.6}, {:.6}, {:.6})], group=\"{}\", name=\"a{:02}_i{:02}\")",
            instance.part_index,
            clean_number(t[0]),
            clean_number(t[1]),
            clean_number(t[2]),
            clean_number(euler[0]),
            clean_number(euler[1]),
            clean_number(euler[2]),
            escape_sculta_string(&assembly.name),
            assembly.index + 1,
            instance_number + 1
        );
    }
    fs::write(scene_path, source.as_bytes()).map_err(|error| {
        export_error(
            format!("无法写入装配源文件 {}", scene_path.display()),
            error,
        )
    })?;
    Ok(scene_path.to_path_buf())
}

/// Quaternion `[x, y, z, w]` → XYZ Euler angles in degrees with the same
/// `R = Rz * Ry * Rx` convention used by Three.js `"XYZ"` and Sculta `rot()`.
pub(crate) fn quaternion_to_euler_xyz(rotation: [f64; 4]) -> [f64; 3] {
    let [mut x, mut y, mut z, mut w] = rotation;
    let norm_sq = x * x + y * y + z * z + w * w;
    if !norm_sq.is_finite() || norm_sq < 1e-12 {
        x = 0.0;
        y = 0.0;
        z = 0.0;
        w = 1.0;
    } else {
        let inv = 1.0 / norm_sq.sqrt();
        x *= inv;
        y *= inv;
        z *= inv;
        w *= inv;
    }
    let m11 = 1.0 - 2.0 * (y * y + z * z);
    let m12 = 2.0 * (x * y - z * w);
    let m13 = 2.0 * (x * z + y * w);
    let m21 = 2.0 * (x * y + z * w);
    let m31 = 2.0 * (x * z - y * w);
    let m32 = 2.0 * (y * z + x * w);
    let m33 = 1.0 - 2.0 * (x * x + y * y);
    let sy = (-m31).clamp(-1.0, 1.0);
    let beta = sy.asin();
    let (alpha, gamma) = if sy.abs() < 0.9999999 {
        (m32.atan2(m33), m21.atan2(m11))
    } else if sy > 0.0 {
        (m12.atan2(m13), 0.0)
    } else {
        ((-m12).atan2(-m13), 0.0)
    };
    [alpha.to_degrees(), beta.to_degrees(), gamma.to_degrees()]
}

fn build_readme(job: &ProjectExportJob, assets: &[GeneratedAsset]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {} · 交付包", job.project_name);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "由 3D2Everything 自动导出。坐标单位为 mm；装配体已按工程中的实例位置与朝向摆放。"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## 包含内容");
    let _ = writeln!(out);
    let _ = writeln!(out, "- 零件：{} 个", job.parts.len());
    let _ = writeln!(out, "- 装配体：{} 个", job.assemblies.len());
    let selected: Vec<&str> = job.formats.iter().map(|format| format.section()).collect();
    let _ = writeln!(out, "- 格式：{}", selected.join("、"));
    let _ = writeln!(out);

    if job.formats.contains(&GeometryExportFormat::Step) {
        let _ = writeln!(out, "### STEP");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "AP214、mm。`STEP/装配体/` 为自包含装配文件，建议 SolidWorks 等 CAD 用户优先打开；`STEP/零件/` 为逐零件单实体文件。装配 STEP 保留固定位置、分组与基础颜色，但不包含原生参数化特征和配合。"
        );
        let _ = writeln!(out);
    }
    if job.formats.contains(&GeometryExportFormat::Glb) {
        let _ = writeln!(out, "### GLB");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "二进制 glTF 2.0。`GLB/装配体/` 为已装配的整车模型，`GLB/零件/` 为单件模型；可用于通用 3D 查看器、演示或实时场景。"
        );
        let _ = writeln!(out);
    }
    if job.formats.contains(&GeometryExportFormat::Stl) {
        let _ = writeln!(out, "### STL");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "`STL/` 为逐零件网格，每个零件一个文件，适合切片与 3D 打印。"
        );
        let _ = writeln!(out);
    }
    if job.formats.contains(&GeometryExportFormat::ThreeMf) {
        let _ = writeln!(out, "### 3MF");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "`3MF/` 为逐零件 3MF 文件，每个零件一个文件，适合现代切片软件。"
        );
        let _ = writeln!(out);
    }
    if job.formats.iter().any(|format| format.is_drawing()) {
        let _ = writeln!(out, "### 四视图工程图（PDF / SVG / DXF）");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "`DRAWING/` 下为每个装配体生成四视图参考图，包含正视图（X-Z）、右视图（Y-Z）、俯视图（X-Y）和等轴测线框，并带总体尺寸、标题栏。该图纸是参考级工程图，不含完整尺寸公差、形位公差、表面粗糙度、BOM 或制造技术要求；生产用图仍需在 CAD 中补充和审核。"
        );
        let _ = writeln!(out);
    }

    if !assets.is_empty() {
        let _ = writeln!(out, "## 文件清单");
        let _ = writeln!(out);
        for format in &job.formats {
            let _ = writeln!(out, "### {}", format.section());
            let _ = writeln!(out);
            for asset in assets
                .iter()
                .filter(|asset| asset.format == format.as_str())
            {
                let _ = writeln!(
                    out,
                    "- `{}`（{}，{:.1} KB）",
                    asset.archive_rel,
                    match asset.kind {
                        "assembly" => "装配体",
                        "drawing" => "工程图",
                        _ => "零件",
                    },
                    asset.bytes as f64 / 1024.0
                );
            }
            let _ = writeln!(out);
        }
    }

    if !job.assemblies.is_empty() {
        let _ = writeln!(out, "## 装配体");
        let _ = writeln!(out);
        for assembly in &job.assemblies {
            let _ = writeln!(
                out,
                "- {}：{} 个实例",
                assembly.name,
                assembly.instances.len()
            );
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "## 零件索引");
    let _ = writeln!(out);
    for part in &job.parts {
        if let Some(triangles) = part.triangles {
            let _ = writeln!(
                out,
                "- {} · {}（{} 三角面）",
                part.file_stem, part.name, triangles
            );
        } else {
            let _ = writeln!(out, "- {} · {}", part.file_stem, part.name);
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "> 说明：这是按已保存脚本与已生成几何导出的交付快照；如需修改参数或重新运行 Sculta，请使用 3D2Everything 原生工程。"
    );
    out
}

// ---------------------------------------------------------------------------
// Minimal streaming ZIP writer (deflate + UTF-8 names + one central directory)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ZipEntry {
    name: String,
    crc: u32,
    compressed: u32,
    uncompressed: u32,
    offset: u32,
}

struct ZipWriter {
    file: File,
    entries: Vec<ZipEntry>,
    dos_time: u16,
    dos_date: u16,
}

impl ZipWriter {
    fn create(path: &Path) -> Result<Self, CoreError> {
        let file = File::create(path)
            .map_err(|error| export_error(format!("无法创建 {}", path.display()), error))?;
        let (dos_time, dos_date) = dos_now();
        Ok(Self {
            file,
            entries: Vec::new(),
            dos_time,
            dos_date,
        })
    }

    fn add_file(&mut self, source: &Path, archive_path: &str) -> Result<(), CoreError> {
        let mut input = File::open(source)
            .map_err(|error| export_error(format!("无法读取 {}", source.display()), error))?;
        let size = input
            .metadata()
            .map_err(|error| export_error(format!("无法读取 {}", source.display()), error))?
            .len();
        let uncompressed = u32::try_from(size).map_err(|_| {
            CoreError::ExportFailed(format!("文件“{}”超过 4 GB，无法打包。", source.display()))
        })?;
        let name = archive_path.replace('\\', "/");
        if name.is_empty() || name.starts_with('/') || name.contains("..") {
            return Err(CoreError::ExportFailed(format!(
                "无效的压缩包条目名“{archive_path}”。"
            )));
        }
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| CoreError::ExportFailed(format!("压缩包条目名过长：“{name}”。")))?;
        let offset_u64 = self
            .file
            .stream_position()
            .map_err(|error| export_error("无法写入导出包", error))?;
        let offset = u32::try_from(offset_u64)
            .map_err(|_| CoreError::ExportFailed("导出包超过 4 GB，无法写入 ZIP。".to_owned()))?;

        let mut header = Vec::with_capacity(30 + name_bytes.len());
        put_u32(&mut header, 0x0403_4b50);
        put_u16(&mut header, 20);
        put_u16(&mut header, 0x0800);
        put_u16(&mut header, 8);
        put_u16(&mut header, self.dos_time);
        put_u16(&mut header, self.dos_date);
        put_u32(&mut header, 0);
        put_u32(&mut header, 0);
        put_u32(&mut header, 0);
        put_u16(&mut header, name_len);
        put_u16(&mut header, 0);
        header.extend_from_slice(name_bytes);
        self.file
            .write_all(&header)
            .map_err(|error| export_error("无法写入导出包", error))?;
        let data_start = self
            .file
            .stream_position()
            .map_err(|error| export_error("无法写入导出包", error))?;

        let mut crc = Crc::new();
        let mut buffer = [0u8; 64 * 1024];
        {
            let mut encoder = DeflateEncoder::new(&mut self.file, Compression::new(6));
            loop {
                let read = input.read(&mut buffer).map_err(|error| {
                    export_error(format!("无法读取 {}", source.display()), error)
                })?;
                if read == 0 {
                    break;
                }
                crc.update(&buffer[..read]);
                encoder
                    .write_all(&buffer[..read])
                    .map_err(|error| export_error("无法压缩导出文件", error))?;
            }
            encoder
                .finish()
                .map_err(|error| export_error("无法完成导出文件压缩", error))?;
        }
        let data_end = self
            .file
            .stream_position()
            .map_err(|error| export_error("无法写入导出包", error))?;
        let compressed = u32::try_from(data_end - data_start).map_err(|_| {
            CoreError::ExportFailed("压缩后的文件超过 4 GB，无法写入 ZIP。".to_owned())
        })?;
        let crc_value = crc.sum();
        self.file
            .seek(SeekFrom::Start(offset_u64 + 14))
            .map_err(|error| export_error("无法写入导出包", error))?;
        self.file
            .write_all(&crc_value.to_le_bytes())
            .and_then(|_| self.file.write_all(&compressed.to_le_bytes()))
            .and_then(|_| self.file.write_all(&uncompressed.to_le_bytes()))
            .map_err(|error| export_error("无法写入导出包", error))?;
        self.file
            .seek(SeekFrom::Start(data_end))
            .map_err(|error| export_error("无法写入导出包", error))?;
        self.entries.push(ZipEntry {
            name,
            crc: crc_value,
            compressed,
            uncompressed,
            offset,
        });
        Ok(())
    }

    fn finish(mut self) -> Result<(), CoreError> {
        let central_start = self
            .file
            .stream_position()
            .map_err(|error| export_error("无法完成导出包", error))?;
        for entry in &self.entries {
            let name_bytes = entry.name.as_bytes();
            let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
                CoreError::ExportFailed(format!("压缩包条目名过长：“{}”。", entry.name))
            })?;
            let mut header = Vec::with_capacity(46 + name_bytes.len());
            put_u32(&mut header, 0x0201_4b50);
            put_u16(&mut header, (3 << 8) | 20);
            put_u16(&mut header, 20);
            put_u16(&mut header, 0x0800);
            put_u16(&mut header, 8);
            put_u16(&mut header, self.dos_time);
            put_u16(&mut header, self.dos_date);
            put_u32(&mut header, entry.crc);
            put_u32(&mut header, entry.compressed);
            put_u32(&mut header, entry.uncompressed);
            put_u16(&mut header, name_len);
            put_u16(&mut header, 0);
            put_u16(&mut header, 0);
            put_u16(&mut header, 0);
            put_u16(&mut header, 0);
            put_u32(&mut header, 0o100644_u32 << 16);
            put_u32(&mut header, entry.offset);
            header.extend_from_slice(name_bytes);
            self.file
                .write_all(&header)
                .map_err(|error| export_error("无法完成导出包", error))?;
        }
        let central_end = self
            .file
            .stream_position()
            .map_err(|error| export_error("无法完成导出包", error))?;
        let count = u16::try_from(self.entries.len())
            .map_err(|_| CoreError::ExportFailed("导出包含有过多文件。".to_owned()))?;
        let central_offset = u32::try_from(central_start)
            .map_err(|_| CoreError::ExportFailed("导出包超过 4 GB，无法写入 ZIP。".to_owned()))?;
        let central_size = u32::try_from(central_end - central_start)
            .map_err(|_| CoreError::ExportFailed("导出目录超过 4 GB，无法写入 ZIP。".to_owned()))?;
        let mut end = Vec::with_capacity(22);
        put_u32(&mut end, 0x0605_4b50);
        put_u16(&mut end, 0);
        put_u16(&mut end, 0);
        put_u16(&mut end, count);
        put_u16(&mut end, count);
        put_u32(&mut end, central_size);
        put_u32(&mut end, central_offset);
        put_u16(&mut end, 0);
        self.file
            .write_all(&end)
            .and_then(|_| self.file.flush())
            .map_err(|error| export_error("无法完成导出包", error))?;
        Ok(())
    }
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn dos_now() -> (u16, u16) {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    let (year, month, day) = civil_from_days(days);
    let year = year.clamp(1980, 2107) as u16;
    let dos_date = ((year - 1980) << 9) | ((month as u16) << 5) | day as u16;
    let dos_time = ((hour as u16) << 11) | ((minute as u16) << 5) | (second as u16) / 2;
    (dos_time, dos_date)
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{run_sculta_generation, PartGeometryView, ProjectTemplate};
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
                "d2e-core-delivery-{label}-{}-{nanos}-{serial}",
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

    fn bundled_sculta() -> Option<PathBuf> {
        let candidate =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tools/sculta/extracted/sculta.exe");
        candidate.is_file().then_some(candidate)
    }

    fn open_workspace(dir: &TempDir) -> Workspace {
        let (workspace, warning) = Workspace::open(
            dir.root(),
            dir.path.join("session.json"),
            dir.path.join("legacy-workspace.json"),
        )
        .expect("open temp workspace");
        assert!(warning.is_none());
        workspace
    }

    fn generate(
        workspace: &mut Workspace,
        part_id: &str,
        script: &str,
        binary: &Path,
    ) -> PartGeometryView {
        let job = workspace
            .save_part_script(part_id, script)
            .expect("save script");
        let prepared = run_sculta_generation(&job, binary).expect("evaluate");
        workspace
            .commit_part_geometry(&job, prepared)
            .expect("commit geometry")
    }

    #[test]
    fn euler_conversion_matches_sculta_rotation_order() {
        let x90 = quaternion_to_euler_xyz([0.7071067811865476, 0.0, 0.0, 0.7071067811865475]);
        assert!((x90[0] - 90.0).abs() < 1e-6, "{x90:?}");
        assert!(x90[1].abs() < 1e-6 && x90[2].abs() < 1e-6, "{x90:?}");
        let z180 = quaternion_to_euler_xyz([0.0, 0.0, 1.0, 0.0]);
        assert!(z180[0].abs() < 1e-6 && z180[1].abs() < 1e-6, "{z180:?}");
        assert!((z180[2].abs() - 180.0).abs() < 1e-6, "{z180:?}");
    }

    #[test]
    fn project_export_validates_scripts_geometry_and_formats() {
        let dir = TempDir::new("plan");
        let mut workspace = open_workspace(&dir);
        workspace
            .create_project_from_template("规划测试", ProjectTemplate::Empty)
            .expect("create project");
        workspace.create_part("甲").expect("part A");
        workspace.create_part("乙").expect("part B");
        let parts = workspace.active_project().unwrap().parts.clone();
        let assembly_id = {
            workspace.create_assembly("组合").expect("assembly");
            workspace.active_project().unwrap().assemblies[0].id.clone()
        };
        workspace
            .add_assembly_instance(&assembly_id, &parts[0].id)
            .expect("add A");
        workspace
            .add_assembly_instance(&assembly_id, &parts[1].id)
            .expect("add B");

        // Unknown or empty format selections are rejected clearly.
        let unknown = workspace.plan_project_export(&["x_t".into()]).unwrap_err();
        assert!(unknown.to_string().contains("x_t"));
        let empty = workspace.plan_project_export(&[]).unwrap_err();
        assert!(empty.to_string().contains("至少选择"));

        // No saved scripts yet.
        let missing_scripts = workspace.plan_project_export(&["stl".into()]).unwrap_err();
        assert!(
            missing_scripts.to_string().contains("甲"),
            "{missing_scripts}"
        );
        let no_assembly_formats = workspace.plan_project_export(&["stl".into()]);
        // Scripts must exist even when only part formats are selected.
        assert!(no_assembly_formats.is_err());

        for part in &parts {
            workspace
                .save_part_script(&part.id, "units(\"mm\")\npart = box(10, 8, 4)\n")
                .expect("save simple script");
        }
        // STL/3MF only need saved scripts; STEP/GLB need generated geometry for
        // every assembly instance.
        let plan_stl = workspace
            .plan_project_export(&["stl".into(), "3mf".into()])
            .expect("part-only plan");
        assert_eq!(
            plan_stl.formats,
            vec![GeometryExportFormat::Stl, GeometryExportFormat::ThreeMf]
        );
        assert!(plan_stl.assemblies.is_empty());
        let step_error = workspace.plan_project_export(&["step".into()]).unwrap_err();
        assert!(
            step_error.to_string().contains("尚未生成有效几何"),
            "{step_error}"
        );

        // Once geometry is generated, STEP/GLB include placed assembly files.
        let binary = bundled_sculta().expect("bundled sculta");
        for part in &parts {
            generate(
                &mut workspace,
                &part.id,
                "units(\"mm\")\nmaterial = box(10, 8, 4) | mat(\"Blue\", color=(0.05, 0.2, 0.8))\n",
                &binary,
            );
        }
        let plan = workspace
            .plan_project_export(&["3mf".into(), "glb".into(), "step".into(), "stl".into()])
            .expect("full plan");
        assert_eq!(
            plan.formats,
            vec![
                GeometryExportFormat::Step,
                GeometryExportFormat::Glb,
                GeometryExportFormat::Stl,
                GeometryExportFormat::ThreeMf
            ]
        );
        assert_eq!(plan.parts.len(), 2);
        assert_eq!(plan.assemblies.len(), 1);
        assert!(plan
            .zip_path
            .ends_with("exports/规划测试_交付包_STEP-GLB-STL-3MF.zip"));
    }

    fn read_zip(path: &Path) -> Vec<(String, Vec<u8>)> {
        let bytes = fs::read(path).expect("read zip");
        let eocd = (0..=bytes.len() - 22)
            .rev()
            .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
            .expect("EOCD");
        let count = u16::from_le_bytes(bytes[eocd + 10..eocd + 12].try_into().unwrap());
        let mut offset =
            u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        let mut entries = Vec::new();
        for _ in 0..count {
            assert_eq!(&bytes[offset..offset + 4], &[0x50, 0x4b, 0x01, 0x02]);
            let method = u16::from_le_bytes(bytes[offset + 10..offset + 12].try_into().unwrap());
            let crc = u32::from_le_bytes(bytes[offset + 16..offset + 20].try_into().unwrap());
            let compressed =
                u32::from_le_bytes(bytes[offset + 20..offset + 24].try_into().unwrap()) as usize;
            let uncompressed =
                u32::from_le_bytes(bytes[offset + 24..offset + 28].try_into().unwrap()) as usize;
            let name_len =
                u16::from_le_bytes(bytes[offset + 28..offset + 30].try_into().unwrap()) as usize;
            let extra_len =
                u16::from_le_bytes(bytes[offset + 30..offset + 32].try_into().unwrap()) as usize;
            let comment_len =
                u16::from_le_bytes(bytes[offset + 32..offset + 34].try_into().unwrap()) as usize;
            let local_offset =
                u32::from_le_bytes(bytes[offset + 42..offset + 46].try_into().unwrap()) as usize;
            let name = String::from_utf8(bytes[offset + 46..offset + 46 + name_len].to_vec())
                .expect("utf8 name");
            assert_eq!(
                &bytes[local_offset..local_offset + 4],
                &[0x50, 0x4b, 0x03, 0x04]
            );
            let local_name_len = u16::from_le_bytes(
                bytes[local_offset + 26..local_offset + 28]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let local_extra_len = u16::from_le_bytes(
                bytes[local_offset + 28..local_offset + 30]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let data_start = local_offset + 30 + local_name_len + local_extra_len;
            let data = &bytes[data_start..data_start + compressed];
            let payload = match method {
                0 => data.to_vec(),
                8 => {
                    let mut decoder = flate2::read::DeflateDecoder::new(data);
                    let mut out = Vec::with_capacity(uncompressed);
                    decoder.read_to_end(&mut out).expect("inflate");
                    out
                }
                other => panic!("unexpected method {other}"),
            };
            assert_eq!(payload.len(), uncompressed, "{name}");
            let mut check = Crc::new();
            check.update(&payload);
            assert_eq!(check.sum(), crc, "{name} crc");
            entries.push((name, payload));
            offset += 46 + name_len + extra_len + comment_len;
        }
        entries
    }

    #[test]
    fn project_export_writes_working_zip_with_models_and_drawings() {
        let Some(binary) = bundled_sculta() else {
            eprintln!("skipping delivery export test: bundled sculta.exe missing");
            return;
        };
        let dir = TempDir::new("bundle");
        let mut workspace = open_workspace(&dir);
        workspace
            .create_project_from_template("交付测试", ProjectTemplate::Empty)
            .expect("create project");
        workspace.create_part("甲块").expect("part A");
        workspace.create_part("乙块").expect("part B");
        let parts = workspace.active_project().unwrap().parts.clone();
        let assembly_id = {
            workspace.create_assembly("组合件").expect("assembly");
            workspace.active_project().unwrap().assemblies[0].id.clone()
        };
        workspace
            .add_assembly_instance(&assembly_id, &parts[0].id)
            .expect("add A");
        workspace
            .add_assembly_instance(&assembly_id, &parts[1].id)
            .expect("add B");
        let assembly = workspace.active_project().unwrap().assemblies[0].clone();
        let second_instance = assembly.instances[1].id.clone();
        workspace
            .set_instance_transform(
                &assembly_id,
                &second_instance,
                [24.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("place B");
        for part in &parts {
            generate(
                &mut workspace,
                &part.id,
                "units(\"mm\")\nbody = box(10, 8, 4) | mat(\"Blue\", color=(0.05, 0.2, 0.8))\n",
                &binary,
            );
        }
        let plan = workspace
            .plan_project_export(&[
                "step".into(),
                "glb".into(),
                "stl".into(),
                "3mf".into(),
                "pdf".into(),
                "svg".into(),
                "dxf".into(),
            ])
            .expect("plan export");
        let result = run_project_export(&plan, &binary).expect("run export");
        assert_eq!(
            result.relative_path,
            "exports/交付测试_交付包_STEP-GLB-STL-3MF-PDF-SVG-DXF.zip"
        );
        assert!(result.bytes > 1000);
        let zip_path = PathBuf::from(&result.path);
        assert!(zip_path.is_file());
        assert!(zip_path.ends_with("交付测试_交付包_STEP-GLB-STL-3MF-PDF-SVG-DXF.zip"));
        assert_eq!(result.files.len(), 14, "{:?}", result.files);

        let entries = read_zip(&zip_path);
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        let root = "交付测试_交付包";
        for expected in [
            format!("{root}/README_交付说明.md"),
            format!("{root}/STEP/装配体/01_组合件.step"),
            format!("{root}/STEP/零件/01_甲块.step"),
            format!("{root}/STEP/零件/02_乙块.step"),
            format!("{root}/GLB/装配体/01_组合件.glb"),
            format!("{root}/GLB/零件/01_甲块.glb"),
            format!("{root}/GLB/零件/02_乙块.glb"),
            format!("{root}/STL/01_甲块.stl"),
            format!("{root}/STL/02_乙块.stl"),
            format!("{root}/3MF/01_甲块.3mf"),
            format!("{root}/3MF/02_乙块.3mf"),
            format!("{root}/DRAWING/PDF/装配体/01_组合件.pdf"),
            format!("{root}/DRAWING/SVG/装配体/01_组合件.svg"),
            format!("{root}/DRAWING/DXF/装配体/01_组合件.dxf"),
        ] {
            assert!(
                names.contains(&expected.as_str()),
                "missing {expected}: {names:?}"
            );
        }
        let step_assembly = entries
            .iter()
            .find(|(name, _)| name.ends_with("STEP/装配体/01_组合件.step"))
            .map(|(_, data)| data)
            .unwrap();
        let text = String::from_utf8_lossy(step_assembly);
        assert!(text.starts_with("ISO-10303-21;"));
        assert!(text.trim_end().ends_with("END-ISO-10303-21;"));
        assert_eq!(text.matches("MANIFOLD_SOLID_BREP(").count(), 2);
        assert!(text.contains("PRODUCT('"));
        let glb = entries
            .iter()
            .find(|(name, _)| name.ends_with("GLB/装配体/01_组合件.glb"))
            .map(|(_, data)| data)
            .unwrap();
        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
        let readme = entries
            .iter()
            .find(|(name, _)| name.ends_with("README_交付说明.md"))
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
            .unwrap();
        assert!(readme.contains("交付测试"));
        assert!(readme.contains("STEP/装配体/01_组合件.step"));
        assert!(readme.contains("四视图工程图"));
        let pdf = entries
            .iter()
            .find(|(name, _)| name.ends_with("DRAWING/PDF/装配体/01_组合件.pdf"))
            .map(|(_, data)| data)
            .unwrap();
        assert!(pdf.starts_with(b"%PDF-"), "PDF drawing missing signature");
        let svg = entries
            .iter()
            .find(|(name, _)| name.ends_with("DRAWING/SVG/装配体/01_组合件.svg"))
            .map(|(_, data)| data)
            .unwrap();
        let svg_text = String::from_utf8_lossy(svg);
        assert!(
            svg_text.contains("<svg"),
            "SVG drawing missing root element"
        );
        assert!(svg_text.contains("FRONT (X-Z)"));
        assert!(svg_text.contains("ISOMETRIC 3/4"));
        let dxf = entries
            .iter()
            .find(|(name, _)| name.ends_with("DRAWING/DXF/装配体/01_组合件.dxf"))
            .map(|(_, data)| data)
            .unwrap();
        assert!(String::from_utf8_lossy(dxf).contains("SECTION"));

        // No staging directory may survive a successful package run.
        let leftovers: Vec<String> = fs::read_dir(plan.exports_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(EXPORT_TEMP_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
