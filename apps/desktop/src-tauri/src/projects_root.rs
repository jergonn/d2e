//! Persisted projects-root preference.
//!
//! The chosen location lives in the application data directory so it follows
//! the user across restarts without touching project files. The environment
//! variable `D2E_PROJECTS_ROOT` still has the highest priority.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// File storing the last projects root selected in the UI.
pub const PROJECTS_ROOT_FILE_NAME: &str = "projects-root.json";

const PREFERENCE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SavedProjectsRoot {
    version: u32,
    projects_root: String,
}

/// Read the saved projects root. A missing, corrupt or unsupported preference
/// file is ignored so it can never prevent startup.
pub fn load(data_dir: &Path) -> Option<PathBuf> {
    let bytes = fs::read(data_dir.join(PROJECTS_ROOT_FILE_NAME)).ok()?;
    let saved: SavedProjectsRoot = serde_json::from_slice(&bytes).ok()?;
    if saved.version != PREFERENCE_VERSION {
        return None;
    }
    let root = saved.projects_root.trim();
    if root.is_empty() {
        return None;
    }
    Some(PathBuf::from(root))
}

/// Atomically persist the selected projects root.
pub fn save(data_dir: &Path, root: &Path) -> io::Result<()> {
    let value = root.to_string_lossy();
    if value.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "projects root must not be empty",
        ));
    }
    fs::create_dir_all(data_dir)?;
    let bytes = serde_json::to_vec_pretty(&SavedProjectsRoot {
        version: PREFERENCE_VERSION,
        projects_root: value.into_owned(),
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let target = data_dir.join(PROJECTS_ROOT_FILE_NAME);
    let temporary = data_dir.join(format!(
        "{PROJECTS_ROOT_FILE_NAME}.tmp-{}",
        std::process::id()
    ));
    fs::write(&temporary, &bytes)?;
    if let Err(error) = fs::rename(&temporary, &target) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_data_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "d2e-projects-root-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp data dir");
        dir
    }

    #[test]
    fn save_and_load_round_trip() {
        let data_dir = temp_data_dir("roundtrip");
        let root = data_dir.join("My Projects");
        assert_eq!(load(&data_dir), None);
        save(&data_dir, &root).expect("save preference");
        assert_eq!(load(&data_dir), Some(root));
        let second_root = data_dir.join("Second Location");
        save(&data_dir, &second_root).expect("replace preference");
        assert_eq!(load(&data_dir), Some(second_root));
        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn corrupt_or_unsupported_preference_is_ignored() {
        let data_dir = temp_data_dir("corrupt");
        fs::write(data_dir.join(PROJECTS_ROOT_FILE_NAME), b"not json").expect("write corrupt");
        assert_eq!(load(&data_dir), None);
        fs::write(
            data_dir.join(PROJECTS_ROOT_FILE_NAME),
            br#"{"version":2,"projectsRoot":"C:/Projects"}"#,
        )
        .expect("write unsupported version");
        assert_eq!(load(&data_dir), None);
        let _ = fs::remove_dir_all(&data_dir);
    }
}
