//! Runtime lookup of the pinned Sculta executable.
//!
//! Resolution order is fixed by the host contract:
//!
//! 1. `D2E_SCULTA_BIN` when set and non-empty,
//! 2. the Tauri resource directory (`resources/sculta.exe`, `sculta.exe`),
//! 3. the executable directory (`sculta.exe`, `resources/sculta.exe`),
//! 4. a development fallback: `.tools/sculta/extracted/sculta.exe` found by
//!    walking up from the executable directory and the current directory.
//!
//! The first existing regular file wins. When none exists the typed
//! `sculta_not_available` error lists every checked candidate. The host never
//! uses a shell or PATH lookup: only these direct file paths are considered.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use d2e_core::{CoreError, SCULTA_BIN_ENV};

const BINARY_FILE_NAME: &str = "sculta.exe";
const DEV_BINARY: [&str; 4] = [".tools", "sculta", "extracted", "sculta.exe"];

/// Inputs to [`resolve_sculta_binary`]. Owned so tests can pass isolated
/// environments without mutating process-wide variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScultaSearch {
    /// Value of `D2E_SCULTA_BIN` (read from the environment in production).
    pub env_value: Option<OsString>,
    /// Tauri `resource_dir`, when available.
    pub resource_dir: Option<PathBuf>,
    /// Directory containing the running executable (or test binary).
    pub exe_dir: Option<PathBuf>,
    /// Current working directory for the development fallback.
    pub current_dir: Option<PathBuf>,
}

impl ScultaSearch {
    /// Build the production search from the process environment and paths.
    pub fn from_process(resource_dir: Option<PathBuf>) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let current_dir = std::env::current_dir().ok();
        Self {
            env_value: std::env::var_os(SCULTA_BIN_ENV),
            resource_dir,
            exe_dir,
            current_dir,
        }
    }

    /// Build a test search with an explicit environment value and directories.
    #[cfg(test)]
    pub fn explicit(
        env_value: Option<OsString>,
        resource_dir: Option<PathBuf>,
        exe_dir: Option<PathBuf>,
        current_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            env_value,
            resource_dir,
            exe_dir,
            current_dir,
        }
    }
}

/// Resolve the Sculta executable, or return `sculta_not_available` with the
/// complete list of candidates that were checked.
pub fn resolve_sculta_binary(search: &ScultaSearch) -> Result<PathBuf, CoreError> {
    let mut checked: Vec<PathBuf> = Vec::new();
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(value) = search.env_value.as_ref().filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(value));
    }
    if let Some(resource_dir) = &search.resource_dir {
        candidates.push(resource_dir.join("resources").join(BINARY_FILE_NAME));
        candidates.push(resource_dir.join(BINARY_FILE_NAME));
    }
    if let Some(exe_dir) = &search.exe_dir {
        candidates.push(exe_dir.join(BINARY_FILE_NAME));
        candidates.push(exe_dir.join("resources").join(BINARY_FILE_NAME));
    }

    let check = |candidate: PathBuf, checked: &mut Vec<PathBuf>| -> Option<PathBuf> {
        if checked.iter().any(|seen| seen == &candidate) {
            return None;
        }
        checked.push(candidate.clone());
        candidate.is_file().then_some(candidate)
    };

    for candidate in candidates {
        if let Some(found) = check(candidate, &mut checked) {
            return Ok(found);
        }
    }

    // Development fallback: walk up from the executable and the current
    // directory looking for the repo-local extracted binary.
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = &search.exe_dir {
        starts.push(exe_dir.clone());
    }
    if let Some(current_dir) = &search.current_dir {
        starts.push(current_dir.clone());
    }
    for start in starts {
        for ancestor in start.ancestors() {
            let mut candidate = ancestor.to_path_buf();
            for segment in DEV_BINARY {
                candidate.push(segment);
            }
            if let Some(found) = check(candidate, &mut checked) {
                return Ok(found);
            }
        }
    }

    Err(CoreError::ScultaNotAvailable {
        checked: checked
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
                "d2e-desktop-sculta-bin-{label}-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn touch(&self, relative: &str) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
            fs::write(&path, b"stub").expect("write stub");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn resolution_order_is_env_resource_exe_then_dev_fallback() {
        let dir = TempDir::new("order");
        let env_bin = dir.touch("env/sculta.exe");
        let resource_nested = dir.touch("resource/resources/sculta.exe");
        let resource_flat = dir.touch("resource/sculta.exe");
        let exe_bin = dir.touch("install/sculta.exe");
        let exe_nested = dir.touch("install/resources/sculta.exe");

        let env = ScultaSearch::explicit(
            Some(env_bin.clone().into_os_string()),
            Some(dir.path.join("resource")),
            Some(dir.path.join("install")),
            None,
        );
        assert_eq!(resolve_sculta_binary(&env).unwrap(), env_bin);

        // Missing env path falls through to the resource directory (nested first).
        let missing_env = ScultaSearch::explicit(
            Some(dir.path.join("missing.exe").into_os_string()),
            Some(dir.path.join("resource")),
            Some(dir.path.join("install")),
            None,
        );
        assert_eq!(
            resolve_sculta_binary(&missing_env).unwrap(),
            resource_nested
        );
        fs::remove_file(&resource_nested).unwrap();
        assert_eq!(resolve_sculta_binary(&missing_env).unwrap(), resource_flat);
        fs::remove_dir_all(dir.path.join("resource")).unwrap();
        assert_eq!(resolve_sculta_binary(&missing_env).unwrap(), exe_bin);
        fs::remove_file(dir.path.join("install/sculta.exe")).unwrap();
        assert_eq!(resolve_sculta_binary(&missing_env).unwrap(), exe_nested);
    }

    #[test]
    fn empty_env_is_ignored_and_dev_fallback_walks_up_from_exe_or_cwd() {
        let dir = TempDir::new("dev");
        let repo = dir.path.join("work/repo");
        let dev_bin = dir.touch("work/repo/.tools/sculta/extracted/sculta.exe");
        let exe_dir = repo.join("apps/desktop/src-tauri/target/debug/deps");
        fs::create_dir_all(&exe_dir).unwrap();
        let cwd_dir = repo.join("crates/d2e-core");
        fs::create_dir_all(&cwd_dir).unwrap();

        let from_exe =
            ScultaSearch::explicit(Some(OsString::new()), None, Some(exe_dir.clone()), None);
        assert_eq!(resolve_sculta_binary(&from_exe).unwrap(), dev_bin);

        let from_cwd = ScultaSearch::explicit(None, None, None, Some(cwd_dir));
        assert_eq!(resolve_sculta_binary(&from_cwd).unwrap(), dev_bin);
    }

    #[test]
    fn no_candidate_returns_typed_error_listing_every_checked_location() {
        let dir = TempDir::new("missing");
        let resource = dir.path.join("resource");
        let install = dir.path.join("install");
        fs::create_dir_all(&resource).unwrap();
        fs::create_dir_all(&install).unwrap();
        let search = ScultaSearch::explicit(
            Some(OsString::from(r"C:\custom\missing-sculta.exe")),
            Some(resource.clone()),
            Some(install.clone()),
            Some(dir.path.join("work/project")),
        );
        let error = resolve_sculta_binary(&search).expect_err("nothing exists");
        assert_eq!(error.code(), "sculta_not_available");
        let message = error.to_string();
        for expected in [
            r"C:\custom\missing-sculta.exe",
            "resource/resources/sculta.exe",
            "resource/sculta.exe",
            "install/sculta.exe",
            "install/resources/sculta.exe",
            ".tools/sculta/extracted/sculta.exe",
        ] {
            assert!(
                message.contains(&expected.replace('/', std::path::MAIN_SEPARATOR_STR)),
                "message missing {expected}: {message}"
            );
        }
        assert!(message.contains("Sculta"));
    }
}
