//! Synchronous adapter around the Sculta command-line geometry kernel.
//!
//! Sculta v0.5.0 is a pure-Rust, headless polyhedral modeling engine driven by
//! Sculta-Pipe recipes. This crate is deliberately small: it locates a
//! `sculta` executable (explicit path or [`SCULTA_BIN_ENV`]), runs one
//! `sculta eval` invocation with a hard timeout, parses the JSON observation
//! printed by `--json`, and returns a typed [`EvalReport`].
//!
//! This is the iteration-1 integration spike. It does not bundle the binary,
//! depend on Tauri, or spawn background work. See `docs/sculta-integration.md`
//! for the verified CLI contract, binary hash, and limitations.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use serde::Deserialize;

/// Sculta release this adapter was written and verified against.
pub const SCULTA_VERSION: &str = "0.5.0";

/// Environment variable read by [`Sculta::from_env`] to locate the binary.
pub const SCULTA_BIN_ENV: &str = "D2E_SCULTA_BIN";

/// Default wall-clock limit for one `sculta eval` invocation.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default edge length of a rendered preview image, in pixels.
pub const DEFAULT_PREVIEW_SIZE: u32 = 768;

const MIN_PREVIEW_SIZE: u32 = 16;
const MAX_PREVIEW_SIZE: u32 = 4096;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Windows creation flag that starts a console-subsystem child without a
/// visible console window. Sculta is headless, so its stdout/stderr pipes are
/// the only output we want.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Camera framing for the optional studio preview PNG (`sculta eval --render`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewView {
    Quad,
    Front,
    Back,
    Right,
    Left,
    Top,
    Iso,
}

impl PreviewView {
    /// Value passed to Sculta's `--view` flag.
    pub const fn as_arg(self) -> &'static str {
        match self {
            Self::Quad => "quad",
            Self::Front => "front",
            Self::Back => "back",
            Self::Right => "right",
            Self::Left => "left",
            Self::Top => "top",
            Self::Iso => "iso",
        }
    }
}

/// Output container formats accepted by [`Sculta::export`].
///
/// Sculta chooses the exporter from the output file extension; this enum
/// keeps the adapter's extension mapping and format-specific verification in
/// one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Glb,
    Stl,
    ThreeMf,
    Step,
}

impl ExportFormat {
    /// Lower-case file extension without the dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Glb => "glb",
            Self::Stl => "stl",
            Self::ThreeMf => "3mf",
            Self::Step => "step",
        }
    }

    /// Parse the user-facing format name (`stl`, `3mf`, `glb`, `step`/`stp`).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "glb" => Some(Self::Glb),
            "stl" => Some(Self::Stl),
            "3mf" => Some(Self::ThreeMf),
            "step" | "stp" => Some(Self::Step),
            _ => None,
        }
    }
}

/// Two-dimensional engineering-drawing formats emitted by `sculta draw`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawingFormat {
    Svg,
    Pdf,
    Dxf,
}

impl DrawingFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Pdf => "pdf",
            Self::Dxf => "dxf",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "svg" => Some(Self::Svg),
            "pdf" => Some(Self::Pdf),
            "dxf" => Some(Self::Dxf),
            _ => None,
        }
    }
}

/// Inputs and destination for one evaluation/export.
///
/// The GLB is always written to `<output_dir>/<output_stem>.glb`. When
/// [`preview`](Self::preview) is enabled, a PNG preview is also written to
/// `<output_dir>/<output_stem>.png`. Both names are replaced on every call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOptions {
    /// Directory that receives the outputs. Created if missing.
    pub output_dir: PathBuf,
    /// Output file stem: 1–64 ASCII letters/digits, `-`, or `_`, starting
    /// with a letter or digit. No path separators or dots, so it can never
    /// escape `output_dir`.
    pub output_stem: String,
    /// Also render a PNG preview.
    pub preview: bool,
    /// Preview camera framing. Ignored when `preview` is false.
    pub view: PreviewView,
    /// Preview edge length in pixels, 16–4096. Ignored when `preview` is false.
    pub preview_size: u32,
    /// Enable 2x supersampled antialiasing for the preview.
    pub antialias: bool,
}

impl EvalOptions {
    /// GLB-only export with default preview settings (`Iso`, 768 px, AA on).
    pub fn new(output_dir: impl Into<PathBuf>, output_stem: impl Into<String>) -> Self {
        Self {
            output_dir: output_dir.into(),
            output_stem: output_stem.into(),
            preview: false,
            view: PreviewView::Iso,
            preview_size: DEFAULT_PREVIEW_SIZE,
            antialias: true,
        }
    }

    /// Enable the PNG preview from the given camera.
    pub fn with_preview(mut self, view: PreviewView) -> Self {
        self.preview = true;
        self.view = view;
        self
    }

    /// Set the preview edge length in pixels.
    pub fn with_preview_size(mut self, pixels: u32) -> Self {
        self.preview_size = pixels;
        self
    }

    /// Enable or disable preview antialiasing.
    pub fn with_antialias(mut self, antialias: bool) -> Self {
        self.antialias = antialias;
        self
    }

    /// Path where the GLB will be written: `<output_dir>/<output_stem>.glb`.
    pub fn glb_path(&self) -> PathBuf {
        self.output_dir.join(format!("{}.glb", self.output_stem))
    }

    /// Path where the preview PNG will be written.
    pub fn preview_path(&self) -> PathBuf {
        self.output_dir.join(format!("{}.png", self.output_stem))
    }
}

/// A configured Sculta executable and per-run timeout.
///
/// The value is cheap to clone and holds no child process between calls.
#[derive(Debug, Clone)]
pub struct Sculta {
    binary: PathBuf,
    timeout: Duration,
}

impl Sculta {
    /// Use an explicit executable path (or a bare command name resolved via
    /// the inherited `PATH`). The path is not checked until [`eval`](Self::eval).
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Read the executable path from [`SCULTA_BIN_ENV`].
    ///
    /// Returns [`ScultaError::BinaryNotConfigured`] when the variable is
    /// unset or empty. The path is not checked until [`eval`](Self::eval).
    pub fn from_env() -> Result<Self, ScultaError> {
        binary_from_env_var(env::var_os(SCULTA_BIN_ENV)).map(Self::new)
    }

    /// Override the wall-clock limit for one evaluation (default 30 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The executable path or command name this adapter invokes.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// The wall-clock limit applied to each evaluation.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Evaluate a Sculta-Pipe recipe and export its GLB (plus an optional PNG
    /// preview) into `options.output_dir`.
    ///
    /// Invokes, with arguments passed directly and no shell:
    ///
    /// ```text
    /// sculta eval --json --scene --no-fs --out <out>/<stem>.glb
    ///        [--render <out>/<stem>.png --view <view> --size <px> [--aa]]
    ///        <recipe>
    /// ```
    ///
    /// All paths are made absolute first, `output_dir` is created if needed,
    /// and stale outputs with the same stem are removed before the run. On
    /// success the returned [`EvalReport`] also includes Sculta's own stdout
    /// (`--json` observation) and stderr. On any failure, outputs are never
    /// reported as valid.
    pub fn eval(&self, recipe: &Path, options: &EvalOptions) -> Result<EvalReport, ScultaError> {
        validate_stem(&options.output_stem).map_err(ScultaError::InvalidOptions)?;
        if options.preview && !(MIN_PREVIEW_SIZE..=MAX_PREVIEW_SIZE).contains(&options.preview_size)
        {
            return Err(ScultaError::InvalidOptions(format!(
                "preview_size must be between {MIN_PREVIEW_SIZE} and {MAX_PREVIEW_SIZE} pixels, got {}",
                options.preview_size
            )));
        }

        let recipe = absolute(recipe)?;
        if !recipe.is_file() {
            return Err(ScultaError::RecipeNotFound(recipe));
        }
        let output_dir = absolute(&options.output_dir)?;
        fs::create_dir_all(&output_dir).map_err(|source| ScultaError::Io {
            action: "create output directory",
            path: output_dir.clone(),
            source,
        })?;

        let glb_path = output_dir.join(format!("{}.glb", options.output_stem));
        let preview_file = output_dir.join(format!("{}.png", options.output_stem));
        remove_if_exists(&glb_path)?;
        remove_if_exists(&preview_file)?;
        let preview_path = options.preview.then_some(preview_file);

        let mut cmd = Command::new(&self.binary);
        cmd.arg("eval").arg("--json").arg("--scene").arg("--no-fs");
        cmd.arg("--out").arg(&glb_path);
        if let Some(path) = &preview_path {
            cmd.arg("--render").arg(path);
            cmd.arg("--view").arg(options.view.as_arg());
            cmd.arg("--size").arg(options.preview_size.to_string());
            if options.antialias {
                cmd.arg("--aa");
            }
        }
        cmd.arg(&recipe);

        let capture = run_with_timeout(cmd, &self.binary, self.timeout)?;
        let exit_code = capture.status.code();

        if capture.status.success() {
            let raw = match parse_response(&capture.stdout) {
                Ok(raw) => raw,
                Err(source) => {
                    return Err(ScultaError::InvalidResponse {
                        message: source.to_string(),
                        stdout: capture.stdout,
                        stderr: capture.stderr,
                    });
                }
            };
            if !raw.ok {
                return Err(ScultaError::Evaluation {
                    exit_code,
                    message: raw.error.unwrap_or_else(|| {
                        "Sculta reported ok=false without an error message".to_owned()
                    }),
                    stdout: capture.stdout,
                    stderr: capture.stderr,
                });
            }

            let invalid = |message: String| ScultaError::InvalidExport {
                message,
                stdout: capture.stdout.clone(),
                stderr: capture.stderr.clone(),
            };
            let glb_bytes = verify_glb(&glb_path).map_err(&invalid)?;
            let preview_bytes = match &preview_path {
                Some(path) => Some(verify_png(path).map_err(&invalid)?),
                None => None,
            };
            Ok(raw.into_report(
                glb_path,
                glb_bytes,
                preview_path,
                preview_bytes,
                capture.stdout,
                capture.stderr,
            ))
        } else {
            let parsed = parse_response(&capture.stdout);
            let message = match parsed {
                Ok(raw) => raw.error.unwrap_or_else(|| {
                    format!(
                        "Sculta exited with {} without an error message",
                        capture.status
                    )
                }),
                Err(_) => {
                    let stderr = capture.stderr.trim();
                    let stdout = capture.stdout.trim();
                    if !stderr.is_empty() {
                        stderr.to_owned()
                    } else if !stdout.is_empty() {
                        stdout.to_owned()
                    } else {
                        format!("Sculta exited with {}", capture.status)
                    }
                }
            };
            Err(ScultaError::Evaluation {
                exit_code,
                message,
                stdout: capture.stdout,
                stderr: capture.stderr,
            })
        }
    }

    /// Evaluate a Sculta-Pipe recipe and write the requested container to
    /// `output_path`.
    ///
    /// Invokes, with arguments passed directly and no shell:
    ///
    /// ```text
    /// sculta eval --json --scene --no-fs --out <abs output_path> <abs recipe>
    /// ```
    ///
    /// `output_path` must have the extension matching `format`. The parent
    /// directory is created if needed and a stale output with the same path
    /// is removed first. The output is only reported on success and must be
    /// a regular non-empty file (GLB additionally keeps its 12-byte header
    /// and declared-length check). STL and 3MF are verified for existence and
    /// non-emptiness; Sculta itself writes the format selected by extension.
    pub fn export(
        &self,
        recipe: &Path,
        format: ExportFormat,
        output_path: &Path,
    ) -> Result<ExportReport, ScultaError> {
        let expected_extension = format.extension();
        let actual_extension = output_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        if !actual_extension.eq_ignore_ascii_case(expected_extension) {
            return Err(ScultaError::InvalidOptions(format!(
                "export output must end in .{expected_extension}, got {}",
                output_path.display()
            )));
        }
        let recipe = absolute(recipe)?;
        if !recipe.is_file() {
            return Err(ScultaError::RecipeNotFound(recipe));
        }
        let output_path = absolute(output_path)?;
        if output_path.file_name().is_none() {
            return Err(ScultaError::InvalidOptions(format!(
                "export output path has no file name: {}",
                output_path.display()
            )));
        }
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|source| ScultaError::Io {
                action: "create output directory",
                path: parent.to_path_buf(),
                source,
            })?;
        }
        remove_if_exists(&output_path)?;

        let mut cmd = Command::new(&self.binary);
        cmd.arg("eval").arg("--json").arg("--scene").arg("--no-fs");
        cmd.arg("--out").arg(&output_path);
        cmd.arg(&recipe);

        let capture = run_with_timeout(cmd, &self.binary, self.timeout)?;
        let exit_code = capture.status.code();
        if capture.status.success() {
            let raw = match parse_response(&capture.stdout) {
                Ok(raw) => raw,
                Err(source) => {
                    return Err(ScultaError::InvalidResponse {
                        message: source.to_string(),
                        stdout: capture.stdout,
                        stderr: capture.stderr,
                    });
                }
            };
            if !raw.ok {
                return Err(ScultaError::Evaluation {
                    exit_code,
                    message: raw.error.unwrap_or_else(|| {
                        "Sculta reported ok=false without an error message".to_owned()
                    }),
                    stdout: capture.stdout,
                    stderr: capture.stderr,
                });
            }
            let bytes = match format {
                ExportFormat::Glb => verify_glb(&output_path),
                ExportFormat::Stl | ExportFormat::ThreeMf => verify_non_empty(&output_path),
                ExportFormat::Step => verify_step(&output_path),
            }
            .map_err(|message| ScultaError::InvalidExport {
                message,
                stdout: capture.stdout.clone(),
                stderr: capture.stderr.clone(),
            })?;
            let raw_report = raw.into_report(
                output_path.clone(),
                bytes,
                None,
                None,
                capture.stdout,
                capture.stderr,
            );
            Ok(ExportReport {
                format,
                output_path,
                output_bytes: bytes,
                unit: raw_report.unit,
                elapsed_ms: raw_report.elapsed_ms,
                parts: raw_report.parts,
                warnings: raw_report.warnings,
                summary: raw_report.summary,
                stdout: raw_report.stdout,
                stderr: raw_report.stderr,
            })
        } else {
            let parsed = parse_response(&capture.stdout);
            let message = match parsed {
                Ok(raw) => raw.error.unwrap_or_else(|| {
                    format!(
                        "Sculta exited with {} without an error message",
                        capture.status
                    )
                }),
                Err(_) => {
                    let stderr = capture.stderr.trim();
                    let stdout = capture.stdout.trim();
                    if !stderr.is_empty() {
                        stderr.to_owned()
                    } else if !stdout.is_empty() {
                        stdout.to_owned()
                    } else {
                        format!("Sculta exited with {}", capture.status)
                    }
                }
            };
            Err(ScultaError::Evaluation {
                exit_code,
                message,
                stdout: capture.stdout,
                stderr: capture.stderr,
            })
        }
    }

    /// Evaluate a scene recipe that imports generated part GLBs from
    /// `import_root` and write the requested container to `output_path`.
    ///
    /// Unlike [`Self::export`], this intentionally enables Sculta's restricted
    /// filesystem mode for exactly one directory (`--allow-import-dir`). The
    /// recipe is still passed as a file path and every import path is validated
    /// by Sculta to stay inside `import_root`.
    pub fn export_scene_with_import_root(
        &self,
        recipe: &Path,
        format: ExportFormat,
        output_path: &Path,
        import_root: &Path,
    ) -> Result<ExportReport, ScultaError> {
        let expected_extension = format.extension();
        let actual_extension = output_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        if !actual_extension.eq_ignore_ascii_case(expected_extension) {
            return Err(ScultaError::InvalidOptions(format!(
                "export output must end in .{expected_extension}, got {}",
                output_path.display()
            )));
        }
        let recipe = absolute(recipe)?;
        if !recipe.is_file() {
            return Err(ScultaError::RecipeNotFound(recipe));
        }
        let output_path = absolute(output_path)?;
        if output_path.file_name().is_none() {
            return Err(ScultaError::InvalidOptions(format!(
                "export output path has no file name: {}",
                output_path.display()
            )));
        }
        let import_root = absolute(import_root)?;
        if !import_root.is_dir() {
            return Err(ScultaError::InvalidOptions(format!(
                "import root is not a directory: {}",
                import_root.display()
            )));
        }
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|source| ScultaError::Io {
                action: "create output directory",
                path: parent.to_path_buf(),
                source,
            })?;
        }
        remove_if_exists(&output_path)?;

        let mut cmd = Command::new(&self.binary);
        cmd.arg("eval").arg("--json").arg("--scene");
        cmd.arg("--allow-import-dir").arg(&import_root);
        cmd.arg("--out").arg(&output_path);
        cmd.arg(&recipe);
        let capture = run_with_timeout(cmd, &self.binary, self.timeout)?;
        let exit_code = capture.status.code();
        if !capture.status.success() {
            let parsed = parse_response(&capture.stdout);
            let message = match parsed {
                Ok(raw) => raw.error.unwrap_or_else(|| {
                    format!(
                        "Sculta exited with {} without an error message",
                        capture.status
                    )
                }),
                Err(_) => {
                    let stderr = capture.stderr.trim();
                    let stdout = capture.stdout.trim();
                    if !stderr.is_empty() {
                        stderr.to_owned()
                    } else if !stdout.is_empty() {
                        stdout.to_owned()
                    } else {
                        format!("Sculta exited with {}", capture.status)
                    }
                }
            };
            return Err(ScultaError::Evaluation {
                exit_code,
                message,
                stdout: capture.stdout,
                stderr: capture.stderr,
            });
        }
        let raw = match parse_response(&capture.stdout) {
            Ok(raw) => raw,
            Err(source) => {
                return Err(ScultaError::InvalidResponse {
                    message: source.to_string(),
                    stdout: capture.stdout,
                    stderr: capture.stderr,
                });
            }
        };
        if !raw.ok {
            return Err(ScultaError::Evaluation {
                exit_code,
                message: raw.error.unwrap_or_else(|| {
                    "Sculta reported ok=false without an error message".to_owned()
                }),
                stdout: capture.stdout,
                stderr: capture.stderr,
            });
        }
        let bytes = match format {
            ExportFormat::Glb => verify_glb(&output_path),
            ExportFormat::Stl | ExportFormat::ThreeMf => verify_non_empty(&output_path),
            ExportFormat::Step => verify_step(&output_path),
        }
        .map_err(|message| ScultaError::InvalidExport {
            message,
            stdout: capture.stdout.clone(),
            stderr: capture.stderr.clone(),
        })?;
        let raw_report = raw.into_report(
            output_path.clone(),
            bytes,
            None,
            None,
            capture.stdout,
            capture.stderr,
        );
        Ok(ExportReport {
            format,
            output_path,
            output_bytes: bytes,
            unit: raw_report.unit,
            elapsed_ms: raw_report.elapsed_ms,
            parts: raw_report.parts,
            warnings: raw_report.warnings,
            summary: raw_report.summary,
            stdout: raw_report.stdout,
            stderr: raw_report.stderr,
        })
    }

    /// Export a three-view + isometric technical drawing from a saved recipe.
    /// Uses Sculta's `draw` command with no file access.
    pub fn draw(
        &self,
        recipe: &Path,
        format: DrawingFormat,
        output_path: &Path,
        callouts: bool,
    ) -> Result<u64, ScultaError> {
        self.draw_impl(recipe, format, output_path, callouts, None)
    }

    /// Export a placed assembly drawing from a generated scene that may import
    /// part GLBs from exactly `import_root`.
    pub fn draw_scene_with_import_root(
        &self,
        recipe: &Path,
        format: DrawingFormat,
        output_path: &Path,
        callouts: bool,
        import_root: &Path,
    ) -> Result<u64, ScultaError> {
        self.draw_impl(recipe, format, output_path, callouts, Some(import_root))
    }

    fn draw_impl(
        &self,
        recipe: &Path,
        format: DrawingFormat,
        output_path: &Path,
        callouts: bool,
        import_root: Option<&Path>,
    ) -> Result<u64, ScultaError> {
        let actual_extension = output_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        if !actual_extension.eq_ignore_ascii_case(format.extension()) {
            return Err(ScultaError::InvalidOptions(format!(
                "drawing output must end in .{}, got {}",
                format.extension(),
                output_path.display()
            )));
        }
        let recipe = absolute(recipe)?;
        if !recipe.is_file() {
            return Err(ScultaError::RecipeNotFound(recipe));
        }
        let output_path = absolute(output_path)?;
        if output_path.file_name().is_none() {
            return Err(ScultaError::InvalidOptions(format!(
                "drawing output path has no file name: {}",
                output_path.display()
            )));
        }
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|source| ScultaError::Io {
                action: "create drawing output directory",
                path: parent.to_path_buf(),
                source,
            })?;
        }
        remove_if_exists(&output_path)?;

        let import_root = match import_root {
            Some(root) => {
                let root = absolute(root)?;
                if !root.is_dir() {
                    return Err(ScultaError::InvalidOptions(format!(
                        "import root is not a directory: {}",
                        root.display()
                    )));
                }
                Some(root)
            }
            None => None,
        };
        let mut cmd = Command::new(&self.binary);
        cmd.arg("draw").arg("--scene");
        if let Some(root) = &import_root {
            cmd.arg("--allow-import-dir").arg(root);
        } else {
            cmd.arg("--no-fs");
        }
        if callouts {
            cmd.arg("--callouts");
        }
        cmd.arg("--out").arg(&output_path).arg(&recipe);
        let capture = run_with_timeout(cmd, &self.binary, self.timeout)?;
        if !capture.status.success() {
            let message = if !capture.stderr.trim().is_empty() {
                capture.stderr.trim().to_owned()
            } else if !capture.stdout.trim().is_empty() {
                capture.stdout.trim().to_owned()
            } else {
                format!("Sculta draw exited with {}", capture.status)
            };
            return Err(ScultaError::Evaluation {
                exit_code: capture.status.code(),
                message,
                stdout: capture.stdout,
                stderr: capture.stderr,
            });
        }
        verify_drawing(&output_path, format).map_err(|message| ScultaError::InvalidExport {
            message,
            stdout: capture.stdout,
            stderr: capture.stderr,
        })
    }
}

/// Successful evaluation/export result.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalReport {
    /// Absolute path of the exported GLB (`glTF` binary v2).
    pub glb_path: PathBuf,
    /// Size of the GLB in bytes, after checking its 12-byte header.
    pub glb_bytes: u64,
    /// Absolute path of the preview PNG, when preview rendering was requested.
    pub preview_path: Option<PathBuf>,
    /// Size of the preview PNG in bytes.
    pub preview_bytes: Option<u64>,
    /// Unit reported in the JSON observation, when present (e.g. `"mm"`).
    pub unit: Option<String>,
    /// Sculta's own evaluation time in milliseconds, when reported.
    pub elapsed_ms: Option<f64>,
    /// Per-part geometry observations, sorted by part name.
    pub parts: Vec<PartSummary>,
    /// Non-fatal Sculta warnings (also echoed on stderr for some runs).
    pub warnings: Vec<String>,
    /// Sculta's human-readable summary (the JSON `text` field).
    pub summary: String,
    /// Raw JSON observation printed by `--json`.
    pub stdout: String,
    /// Raw stderr captured from the process.
    pub stderr: String,
}

/// Successful export through [`Sculta::export`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    /// Container that was written and verified.
    pub format: ExportFormat,
    /// Absolute path of the output file.
    pub output_path: PathBuf,
    /// Size of the output file in bytes.
    pub output_bytes: u64,
    /// Unit reported in the JSON observation, when present (e.g. `"mm"`).
    pub unit: Option<String>,
    /// Sculta's own evaluation time in milliseconds, when reported.
    pub elapsed_ms: Option<f64>,
    /// Per-part geometry observations, sorted by part name.
    pub parts: Vec<PartSummary>,
    /// Non-fatal Sculta warnings.
    pub warnings: Vec<String>,
    /// Sculta's human-readable summary (the JSON `text` field).
    pub summary: String,
    /// Raw JSON observation printed by `--json`.
    pub stdout: String,
    /// Raw stderr captured from the process.
    pub stderr: String,
}

impl EvalReport {
    /// Look up a part by its Sculta name (for example `"chassis"`).
    pub fn part(&self, name: &str) -> Option<&PartSummary> {
        self.parts.iter().find(|part| part.name == name)
    }
}

/// Geometry and manifold observations for one named part.
#[derive(Debug, Clone, PartialEq)]
pub struct PartSummary {
    pub name: String,
    pub vertices: u64,
    pub edges: u64,
    pub faces: u64,
    pub triangles: u64,
    /// Topological genus (2 for a plate with two through holes), when reported.
    pub genus: Option<i64>,
    pub components: u64,
    pub watertight: bool,
    pub consistent_winding: bool,
    pub non_manifold_edges: u64,
    pub boundary_edges: u64,
    /// Volume in model units cubed, when the part is closed.
    pub volume: Option<f64>,
    /// Surface area in model units squared, when reported.
    pub surface_area: Option<f64>,
    /// Bounding-box extent `[x, y, z]` in model units.
    pub size: Option<[f64; 3]>,
    pub bbox_min: Option<[f64; 3]>,
    pub bbox_max: Option<[f64; 3]>,
}

impl PartSummary {
    fn from_raw(name: String, raw: RawPart) -> Self {
        Self {
            name,
            vertices: raw.verts,
            edges: raw.edges,
            faces: raw.faces,
            triangles: raw.tris,
            genus: raw.genus,
            components: raw.components,
            watertight: raw.watertight,
            consistent_winding: raw.consistent_winding,
            non_manifold_edges: raw.non_manifold_edges,
            boundary_edges: raw.boundary_edges,
            volume: raw.volume,
            surface_area: raw.surface_area,
            size: raw.size,
            bbox_min: raw.bbox_min,
            bbox_max: raw.bbox_max,
        }
    }
}

/// Everything that can go wrong before or during one evaluation.
#[derive(Debug)]
pub enum ScultaError {
    /// [`Sculta::from_env`] found no usable `D2E_SCULTA_BIN` value.
    BinaryNotConfigured,
    /// The executable could not be found where requested.
    BinaryNotFound { path: PathBuf },
    /// The recipe file does not exist or is not a regular file.
    RecipeNotFound(PathBuf),
    /// Invalid adapter options, such as an unsafe output stem.
    InvalidOptions(String),
    /// Filesystem work around the process failed (create dir, remove stale output, resolve path).
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    /// The executable exists but could not be started.
    Spawn { binary: PathBuf, source: io::Error },
    /// The process exceeded the configured timeout and was killed.
    Timeout {
        timeout: Duration,
        stdout: String,
        stderr: String,
    },
    /// Sculta exited non-zero, or printed an `{"ok":false}` observation.
    Evaluation {
        exit_code: Option<i32>,
        message: String,
        stdout: String,
        stderr: String,
    },
    /// Sculta exited 0 but stdout was not the expected JSON observation.
    InvalidResponse {
        message: String,
        stdout: String,
        stderr: String,
    },
    /// Sculta reported success, but the expected GLB/PNG is missing or invalid.
    InvalidExport {
        message: String,
        stdout: String,
        stderr: String,
    },
}

impl fmt::Display for ScultaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryNotConfigured => write!(
                f,
                "Sculta binary not configured: set {SCULTA_BIN_ENV} to the sculta executable path"
            ),
            Self::BinaryNotFound { path } => write!(
                f,
                "Sculta binary not found: {} (set {SCULTA_BIN_ENV} or bundle the sidecar)",
                path.display()
            ),
            Self::RecipeNotFound(path) => {
                write!(f, "Sculta recipe not found: {}", path.display())
            }
            Self::InvalidOptions(message) => write!(f, "invalid Sculta adapter options: {message}"),
            Self::Io {
                action,
                path,
                source,
            } => write!(
                f,
                "Sculta adapter I/O error while trying to {action} {}: {source}",
                path.display()
            ),
            Self::Spawn { binary, source } => write!(
                f,
                "failed to start Sculta binary {}: {source}",
                binary.display()
            ),
            Self::Timeout { timeout, .. } => {
                write!(
                    f,
                    "Sculta evaluation timed out after {timeout:?} and was killed"
                )
            }
            Self::Evaluation {
                exit_code, message, ..
            } => {
                let code = exit_code.map_or_else(
                    || "none (terminated by signal)".to_owned(),
                    |code| code.to_string(),
                );
                write!(f, "Sculta evaluation failed (exit code {code}): {message}")
            }
            Self::InvalidResponse { message, .. } => {
                write!(f, "could not parse Sculta JSON response: {message}")
            }
            Self::InvalidExport { message, .. } => {
                write!(
                    f,
                    "Sculta reported success but its output is invalid: {message}"
                )
            }
        }
    }
}

impl std::error::Error for ScultaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } | Self::Spawn { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    elapsed_ms: Option<f64>,
    #[serde(default)]
    parts: BTreeMap<String, RawPart>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    unit: Option<String>,
}

impl RawResponse {
    fn into_report(
        self,
        glb_path: PathBuf,
        glb_bytes: u64,
        preview_path: Option<PathBuf>,
        preview_bytes: Option<u64>,
        stdout: String,
        stderr: String,
    ) -> EvalReport {
        EvalReport {
            glb_path,
            glb_bytes,
            preview_path,
            preview_bytes,
            unit: self.unit,
            elapsed_ms: self.elapsed_ms,
            parts: self
                .parts
                .into_iter()
                .map(|(name, raw)| PartSummary::from_raw(name, raw))
                .collect(),
            warnings: self.warnings,
            summary: self.text,
            stdout,
            stderr,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawPart {
    #[serde(default)]
    verts: u64,
    #[serde(default)]
    edges: u64,
    #[serde(default)]
    faces: u64,
    #[serde(default)]
    tris: u64,
    #[serde(default)]
    genus: Option<i64>,
    #[serde(default)]
    watertight: bool,
    #[serde(default)]
    consistent_winding: bool,
    #[serde(default)]
    non_manifold_edges: u64,
    #[serde(default)]
    boundary_edges: u64,
    #[serde(default)]
    components: u64,
    #[serde(default)]
    volume: Option<f64>,
    #[serde(default)]
    surface_area: Option<f64>,
    #[serde(default)]
    size: Option<[f64; 3]>,
    #[serde(default)]
    bbox_min: Option<[f64; 3]>,
    #[serde(default)]
    bbox_max: Option<[f64; 3]>,
}

struct Capture {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn binary_from_env_var(value: Option<OsString>) -> Result<PathBuf, ScultaError> {
    match value {
        Some(value) if !value.is_empty() => Ok(PathBuf::from(value)),
        _ => Err(ScultaError::BinaryNotConfigured),
    }
}

fn validate_stem(stem: &str) -> Result<(), String> {
    let valid = !stem.is_empty()
        && stem.len() <= 64
        && stem
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "output_stem must be 1..=64 ASCII letters or digits with optional '-' or '_' \
             and start with a letter or digit; got {stem:?}"
        ))
    }
}

fn absolute(path: &Path) -> Result<PathBuf, ScultaError> {
    std::path::absolute(path).map_err(|source| ScultaError::Io {
        action: "resolve path",
        path: path.to_path_buf(),
        source,
    })
}

fn remove_if_exists(path: &Path) -> Result<(), ScultaError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ScultaError::Io {
            action: "remove stale output",
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn run_with_timeout(
    mut cmd: Command,
    binary: &Path,
    timeout: Duration,
) -> Result<Capture, ScultaError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            ScultaError::BinaryNotFound {
                path: binary.to_path_buf(),
            }
        } else {
            ScultaError::Spawn {
                binary: binary.to_path_buf(),
                source,
            }
        }
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = stdout_pipe.map(|pipe| thread::spawn(move || read_all(pipe)));
    let stderr_reader = stderr_pipe.map(|pipe| thread::spawn(move || read_all(pipe)));

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(5).min(timeout - elapsed));
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_reader(stdout_reader);
                let _ = join_reader(stderr_reader);
                return Err(ScultaError::Io {
                    action: "wait for Sculta process",
                    path: binary.to_path_buf(),
                    source,
                });
            }
        }
    };

    let stdout = String::from_utf8_lossy(&join_reader(stdout_reader)).into_owned();
    let stderr = String::from_utf8_lossy(&join_reader(stderr_reader)).into_owned();
    match status {
        Some(status) => Ok(Capture {
            status,
            stdout,
            stderr,
        }),
        None => Err(ScultaError::Timeout {
            timeout,
            stdout,
            stderr,
        }),
    }
}

fn read_all(mut pipe: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    bytes
}

fn join_reader(reader: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

fn parse_response(stdout: &str) -> Result<RawResponse, serde_json::Error> {
    serde_json::from_str(stdout.trim().trim_start_matches('\u{feff}'))
}

fn read_prefix(path: &Path, len: usize) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut prefix = Vec::with_capacity(len);
    file.take(len as u64)
        .read_to_end(&mut prefix)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(prefix)
}

fn verify_glb(path: &Path) -> Result<u64, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Sculta did not write {}: {e}", path.display()))?
        .len();
    let header = read_prefix(path, 12)?;
    if header.len() < 12 {
        return Err(format!(
            "GLB {} is too short ({size} bytes)",
            path.display()
        ));
    }
    if &header[0..4] != b"glTF" {
        return Err(format!(
            "GLB {} does not start with the glTF magic bytes",
            path.display()
        ));
    }
    let version = u32::from_le_bytes(header[4..8].try_into().expect("4-byte version field"));
    if version != 2 {
        return Err(format!(
            "GLB {} uses glTF container version {version}, expected 2",
            path.display()
        ));
    }
    let declared = u64::from(u32::from_le_bytes(
        header[8..12].try_into().expect("4-byte length field"),
    ));
    if declared != size {
        return Err(format!(
            "GLB {} declares {declared} bytes but is {size} bytes on disk",
            path.display()
        ));
    }
    Ok(size)
}

fn verify_png(path: &Path) -> Result<u64, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Sculta did not write preview {}: {e}", path.display()))?
        .len();
    let prefix = read_prefix(path, PNG_SIGNATURE.len())?;
    if prefix.as_slice() != PNG_SIGNATURE.as_slice() {
        return Err(format!(
            "preview {} is not a PNG (missing PNG signature)",
            path.display()
        ));
    }
    Ok(size)
}

fn verify_non_empty(path: &Path) -> Result<u64, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Sculta did not write {}: {e}", path.display()))?
        .len();
    if size == 0 {
        return Err(format!("Sculta wrote an empty file {}", path.display()));
    }
    Ok(size)
}

fn verify_step(path: &Path) -> Result<u64, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Sculta did not write {}: {e}", path.display()))?
        .len();
    let prefix = read_prefix(path, 32)?;
    if !prefix.starts_with(b"ISO-10303-21;") {
        return Err(format!(
            "STEP {} is not an ISO-10303-21 exchange file",
            path.display()
        ));
    }
    if size < 32 {
        return Err(format!(
            "STEP {} is too short ({size} bytes)",
            path.display()
        ));
    }
    let mut file =
        fs::File::open(path).map_err(|e| format!("Cannot open STEP {}: {e}", path.display()))?;
    let mut tail = vec![0u8; 64];
    let start = size.saturating_sub(64);
    file.seek(std::io::SeekFrom::Start(start))
        .map_err(|e| format!("Cannot seek STEP {}: {e}", path.display()))?;
    let read = file
        .read(&mut tail)
        .map_err(|e| format!("Cannot read STEP {}: {e}", path.display()))?;
    tail.truncate(read);
    let text = String::from_utf8_lossy(&tail);
    if !text.contains("END-ISO-10303-21;") {
        return Err(format!(
            "STEP {} does not end with an END-ISO-10303-21 marker",
            path.display()
        ));
    }
    Ok(size)
}

fn verify_drawing(path: &Path, format: DrawingFormat) -> Result<u64, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Sculta did not write drawing {}: {e}", path.display()))?
        .len();
    if size == 0 {
        return Err(format!("Sculta wrote an empty drawing {}", path.display()));
    }
    let prefix = read_prefix(path, 512)?;
    let valid = match format {
        DrawingFormat::Svg => {
            let text = String::from_utf8_lossy(&prefix);
            text.to_ascii_lowercase().contains("<svg")
        }
        DrawingFormat::Pdf => prefix.starts_with(b"%PDF-"),
        DrawingFormat::Dxf => {
            let text = String::from_utf8_lossy(&prefix);
            text.contains("SECTION")
        }
    };
    if !valid {
        return Err(format!(
            "Sculta wrote an invalid {} drawing {}",
            format.extension().to_ascii_uppercase(),
            path.display()
        ));
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const CHASSIS_JSON: &str = concat!(
        r#"{"ok":true,"boolean_approximate":false,"elapsed_ms":2.0238,"parts":{"chassis":"#,
        r#"{"verts":184,"edges":466,"faces":280,"tris":372,"euler":-2,"genus":2,"watertight":true,"#,
        r#""consistent_winding":true,"non_manifold_edges":0,"non_manifold_verts":0,"boundary_edges":0,"#,
        r#""degenerate_faces":0,"nan_verts":0,"components":1,"signed_volume":21794.51498690841,"#,
        r#""volume":21794.51498690841,"surface_area":12234.50336351748,"#,
        r#""bbox_min":[-48.0,-29.0,0.0],"bbox_max":[48.0,29.0,4.0],"size":[96.0,58.0,4.0],"#,
        r#""tags":{"bottom":94,"hole":48,"side":44,"top":94}}},"diff":"+chassis (vol=21794.515)","#,
        r#""warnings":[],"text":"OK [2.02ms] parts=1 unit=mm","unit":"mm"}"#
    );

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "d2e-sculta-unit-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create unique temp dir");
        dir
    }

    #[test]
    fn env_lookup_requires_a_non_empty_binary_path() {
        assert!(matches!(
            binary_from_env_var(None),
            Err(ScultaError::BinaryNotConfigured)
        ));
        assert!(matches!(
            binary_from_env_var(Some(OsString::new())),
            Err(ScultaError::BinaryNotConfigured)
        ));
        assert_eq!(
            binary_from_env_var(Some(OsString::from("C:/tools/sculta.exe"))).unwrap(),
            PathBuf::from("C:/tools/sculta.exe")
        );
        assert!(ScultaError::BinaryNotConfigured
            .to_string()
            .contains(SCULTA_BIN_ENV));
    }

    #[test]
    fn validates_output_stem() {
        for good in ["chassis", "chassis_v2", "A-1"] {
            assert!(validate_stem(good).is_ok(), "{good} should be accepted");
        }
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            "-flag",
            "has space",
            "a.b",
        ] {
            assert!(validate_stem(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn parses_success_observation_into_typed_report() {
        let raw = parse_response(CHASSIS_JSON).expect("fixture JSON parses");
        assert!(raw.ok);
        assert!(raw.error.is_none());
        let report = raw.into_report(
            PathBuf::from("out/chassis.glb"),
            13_468,
            Some(PathBuf::from("out/chassis.png")),
            Some(30_251),
            CHASSIS_JSON.to_owned(),
            String::new(),
        );
        assert_eq!(report.glb_path, PathBuf::from("out/chassis.glb"));
        assert_eq!(report.glb_bytes, 13_468);
        assert_eq!(report.preview_bytes, Some(30_251));
        assert_eq!(report.unit.as_deref(), Some("mm"));
        assert_eq!(report.elapsed_ms, Some(2.0238));
        assert!(report.warnings.is_empty());
        assert_eq!(report.parts.len(), 1);

        let part = report.part("chassis").expect("chassis part");
        assert_eq!(part.vertices, 184);
        assert_eq!(part.edges, 466);
        assert_eq!(part.faces, 280);
        assert_eq!(part.triangles, 372);
        assert_eq!(part.genus, Some(2));
        assert_eq!(part.components, 1);
        assert!(part.watertight);
        assert!(part.consistent_winding);
        assert_eq!(part.non_manifold_edges, 0);
        assert_eq!(part.boundary_edges, 0);
        assert_eq!(part.volume, Some(21_794.514_986_908_41));
        assert_eq!(part.size, Some([96.0, 58.0, 4.0]));
        assert_eq!(part.bbox_min, Some([-48.0, -29.0, 0.0]));
        assert_eq!(part.bbox_max, Some([48.0, 29.0, 4.0]));
        assert!(report.part("missing").is_none());
    }

    #[test]
    fn parses_error_observation_and_rejects_non_json() {
        let raw =
            parse_response(r#"{"error":"line 2: expected ')', got identifier 'cut'","ok":false}"#)
                .expect("error JSON parses");
        assert!(!raw.ok);
        assert_eq!(
            raw.error.as_deref(),
            Some("line 2: expected ')', got identifier 'cut'")
        );
        assert!(raw.parts.is_empty());
        assert!(parse_response("not json").is_err());
        assert!(parse_response("").is_err());
    }

    #[test]
    fn missing_binary_is_reported_as_binary_not_found() {
        let dir = temp_dir("missing-binary");
        let recipe = dir.join("box.sculta");
        fs::write(&recipe, "box(10, 10, 10)").unwrap();
        let missing = dir.join("no-such-sculta.exe");
        let error = Sculta::new(&missing)
            .eval(&recipe, &EvalOptions::new(dir.join("out"), "part"))
            .expect_err("missing binary must fail");
        assert!(
            matches!(&error, ScultaError::BinaryNotFound { path } if path == &missing),
            "unexpected error: {error:?}"
        );
        assert!(error.to_string().contains("not found"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_recipe_and_bad_options_are_rejected_before_spawn() {
        let dir = temp_dir("bad-inputs");
        let sculta = Sculta::new(dir.join("sculta-never-spawned.exe"));

        let missing_recipe = dir.join("missing.sculta");
        let error = sculta
            .eval(&missing_recipe, &EvalOptions::new(dir.join("out"), "part"))
            .expect_err("missing recipe must fail");
        assert!(matches!(error, ScultaError::RecipeNotFound(_)));

        let recipe = dir.join("box.sculta");
        fs::write(&recipe, "box(10, 10, 10)").unwrap();
        let error = sculta
            .eval(&recipe, &EvalOptions::new(dir.join("out"), "../escape"))
            .expect_err("unsafe stem must fail");
        assert!(matches!(error, ScultaError::InvalidOptions(_)));

        let error = sculta
            .eval(
                &recipe,
                &EvalOptions::new(dir.join("out"), "part")
                    .with_preview(PreviewView::Iso)
                    .with_preview_size(1),
            )
            .expect_err("tiny preview must fail");
        assert!(matches!(error, ScultaError::InvalidOptions(_)));
        let _ = fs::remove_dir_all(&dir);
    }
}
