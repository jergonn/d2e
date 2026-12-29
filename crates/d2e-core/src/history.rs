//! Bounded, content-based undo/redo checkpoints for the persisted workspace.
//!
//! A [`History`] stores differences between complete snapshots of the
//! projects root and the `session.json` file. Each checkpoint records the
//! files added, replaced or removed by one mutation, so repeated edits never
//! duplicate large geometry artifacts (GLB, PNG previews, exports) that did
//! not change. Applying a checkpoint rewrites those exact paths from their
//! recorded bytes and removes the files that did not exist at that point,
//! restoring both the on-disk tree and the in-memory [`crate::CoreState`]
//! after a `Workspace::reload`.
//!
//! Snapshots are captured lazily around a mutation (before and after) while
//! the workspace mutex is held by [`crate::Workspace`]. Failed mutations do
//! not call [`History::record`], so they neither push a checkpoint nor clear
//! the redo stack.

use crate::CoreError;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Maximum number of undo checkpoints kept per project root.
pub const MAX_HISTORY_ENTRIES: usize = 50;

/// Number of redo checkpoints kept alongside the undo stack. Keeping both
/// bounded means one serialized checkpoint file exists per live entry, so
/// loading history reproduces the exact stack depth.
const MAX_REDO_ENTRIES: usize = MAX_HISTORY_ENTRIES;

/// Name of the history directory inside the host-provided app data directory.
pub const HISTORY_DIR_NAME: &str = "history";

/// Serialized checkpoint format version.
const HISTORY_FORMAT_VERSION: u32 = 2;

/// File name of the persisted undo/redo state inside the history directory.
const HISTORY_STATE_FILE: &str = "state.json";

/// Maximum size of one serialized checkpoint file (128 MiB).
const MAX_CHECKPOINT_BYTES: u64 = 128 * 1024 * 1024;

/// One reversible transition: `before` restores the prior persisted state,
/// `after` restores the mutated state.
#[derive(Debug, Clone)]
pub struct Checkpoint {
    pub(crate) before: FileDelta,
    pub(crate) after: FileDelta,
}

/// Exact persisted state of the tracked paths at one point in time.
///
/// Paths use `/` separators relative to the app data directory: `projects/...`
/// for project files and `session.json` for the active-project selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDelta {
    /// Files that exist in this state, with exact bytes.
    files: BTreeMap<String, Option<Vec<u8>>>,
    /// Directories that exist in this state even when empty, so folder-only
    /// additions/removals are also restored exactly.
    dirs: BTreeMap<String, bool>,
}

/// Bounded undo/redo stacks of persisted checkpoints.
#[derive(Debug, Clone, Default)]
pub struct History {
    undo: Vec<Checkpoint>,
    redo: Vec<Checkpoint>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Record a completed mutation. Any redo entries are discarded, and the
    /// oldest undo entry is dropped when the bound is exceeded.
    pub fn record(&mut self, checkpoint: Checkpoint) {
        if before_and_after_differ(&checkpoint) {
            self.undo.push(checkpoint);
            self.redo.clear();
            if self.undo.len() > MAX_HISTORY_ENTRIES {
                self.undo.remove(0);
            }
        }
    }

    /// Take the next undo checkpoint (the caller applies it, then pushes it
    /// onto the redo stack once the restore succeeded).
    pub fn pop_undo(&mut self) -> Result<Checkpoint, CoreError> {
        self.undo
            .pop()
            .ok_or_else(|| CoreError::UndoStackEmpty("没有可撤销的操作。".to_owned()))
    }

    /// Take the next redo checkpoint (the caller applies it, then pushes it
    /// onto the undo stack once the restore succeeded).
    pub fn pop_redo(&mut self) -> Result<Checkpoint, CoreError> {
        self.redo
            .pop()
            .ok_or_else(|| CoreError::RedoStackEmpty("没有可重做的操作。".to_owned()))
    }

    /// Inspect the next checkpoint without consuming it.
    pub fn peek_undo(&self) -> Result<&Checkpoint, CoreError> {
        self.undo
            .last()
            .ok_or_else(|| CoreError::UndoStackEmpty("没有可撤销的操作。".to_owned()))
    }

    pub fn peek_redo(&self) -> Result<&Checkpoint, CoreError> {
        self.redo
            .last()
            .ok_or_else(|| CoreError::RedoStackEmpty("没有可重做的操作。".to_owned()))
    }

    /// Consume the checkpoint returned by [`Self::peek_undo`] after it was
    /// successfully restored.
    pub fn consume_undo(&mut self) -> Result<(), CoreError> {
        let checkpoint = self.pop_undo()?;
        self.push_redo(checkpoint);
        Ok(())
    }

    /// Consume the checkpoint returned by [`Self::peek_redo`] after it was
    /// successfully restored.
    pub fn consume_redo(&mut self) -> Result<(), CoreError> {
        let checkpoint = self.pop_redo()?;
        self.push_undo(checkpoint);
        Ok(())
    }

    pub fn push_undo(&mut self, checkpoint: Checkpoint) {
        self.undo.push(checkpoint);
        if self.undo.len() > MAX_HISTORY_ENTRIES {
            self.undo.remove(0);
        }
    }

    pub fn push_redo(&mut self, checkpoint: Checkpoint) {
        self.redo.push(checkpoint);
        if self.redo.len() > MAX_REDO_ENTRIES {
            self.redo.remove(0);
        }
    }
}

fn before_and_after_differ(checkpoint: &Checkpoint) -> bool {
    checkpoint.before.files != checkpoint.after.files
        || checkpoint.before.dirs != checkpoint.after.dirs
}

/// Where the workspace files and persisted history live, relative to the app
/// data directory (`<data_dir>/projects` and `<data_dir>/history`).
#[derive(Debug, Clone)]
pub struct HistoryStore {
    data_dir: PathBuf,
    projects_root: PathBuf,
    session_path: PathBuf,
    history_dir: PathBuf,
}

impl HistoryStore {
    /// `data_dir` is the application data directory; `projects_root` and
    /// `session_path` are the paths passed to [`crate::Workspace::open`].
    /// Checkpoints live in a root-specific subdirectory so switching the
    /// projects root can never undo changes against a different root.
    pub fn new(
        data_dir: impl AsRef<Path>,
        projects_root: impl AsRef<Path>,
        session_path: impl AsRef<Path>,
    ) -> Self {
        let data_dir = data_dir.as_ref().to_path_buf();
        let projects_root = projects_root.as_ref().to_path_buf();
        let session_path = session_path.as_ref().to_path_buf();
        let history_root = data_dir.join(HISTORY_DIR_NAME);
        let history_dir = history_root.join(root_history_key(&projects_root));
        migrate_legacy_history(&history_root, &history_dir);
        Self {
            data_dir,
            projects_root,
            session_path,
            history_dir,
        }
    }

    /// Root of the projects directory tracked by checkpoints.
    pub fn history_dir(&self) -> &Path {
        &self.history_dir
    }

    /// Capture a complete content snapshot of the tracked files on disk.
    pub(crate) fn capture(&self) -> Result<FileDelta, CoreError> {
        let mut delta = FileDelta::default();
        if self.projects_root.is_dir() {
            scan_dir_recursive(&self.projects_root, "projects", &mut delta)?;
        }
        if let Some(bytes) = read_optional_file(&self.session_path)? {
            delta.files.insert("session.json".to_owned(), Some(bytes));
        }
        Ok(delta)
    }

    /// Build a reversible checkpoint between `before` and `after` snapshots,
    /// without touching the history file (the workspace persists the whole
    /// undo/redo state after recording or stepping).
    pub(crate) fn save_checkpoint(
        &self,
        before: FileDelta,
        after: FileDelta,
    ) -> Result<Checkpoint, CoreError> {
        Ok(Checkpoint {
            // `before` restores the prior state: paths whose bytes differed
            // or that existed only before the mutation (None removes them).
            before: FileDelta {
                files: diff_files(&after.files, &before.files),
                dirs: diff_dirs(&after.dirs, &before.dirs),
            },
            // `after` restores the mutated state: paths whose bytes differed
            // or that existed only after the mutation (None removes them).
            after: FileDelta {
                files: diff_files(&before.files, &after.files),
                dirs: diff_dirs(&before.dirs, &after.dirs),
            },
        })
    }

    /// Persist the complete undo/redo state atomically under
    /// `<data_dir>/history/<root-key>/state.json`.
    pub(crate) fn persist(&self, history: &History) -> Result<(), CoreError> {
        fs::create_dir_all(&self.history_dir).map_err(|error| {
            history_error(&self.history_dir, format!("无法创建撤销历史目录：{error}"))
        })?;
        let serialized = SerializedState {
            format_version: HISTORY_FORMAT_VERSION,
            undo: history.undo.iter().map(encode_checkpoint).collect(),
            redo: history.redo.iter().map(encode_checkpoint).collect(),
        };
        let bytes = serde_json::to_vec(&serialized).map_err(|error| {
            history_error(
                Path::new(HISTORY_DIR_NAME),
                format!("无法序列化撤销历史：{error}"),
            )
        })?;
        crate::workspace::atomic_write(&self.history_dir.join(HISTORY_STATE_FILE), &bytes)
    }

    /// Load the persisted undo/redo state. Missing or corrupt state yields an
    /// empty history and never fails workspace startup.
    pub fn load(&self) -> History {
        let path = self.history_dir.join(HISTORY_STATE_FILE);
        let Ok(bytes) = fs::read(&path) else {
            return History::new();
        };
        if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
            return History::new();
        }
        let Ok(state) = serde_json::from_slice::<SerializedState>(&bytes) else {
            return History::new();
        };
        if state.format_version != HISTORY_FORMAT_VERSION {
            return History::new();
        }
        let mut history = History::new();
        for entry in state.undo {
            history.push_undo(decode_checkpoint(entry));
        }
        for entry in state.redo {
            history.push_redo(decode_checkpoint(entry));
        }
        history
    }

    /// Restore the checkpoint's exact file/directory state on disk.
    pub(crate) fn restore(&self, delta: &FileDelta) -> Result<(), CoreError> {
        // Reconstruct the complete target state (unchanged paths are omitted
        // from `delta`) and apply the exact difference from what is on disk.
        let current = self.capture()?;
        let target = apply_delta(&current, delta);
        let to_add_files = diff_files(&current.files, &target.files);
        let history_prefix = format!("{HISTORY_DIR_NAME}/");
        // Remove files absent from the target state, using target's exact file
        // set so no file outside the previous capture survives.
        for rel in current.files.keys() {
            if !target.files.contains_key(rel) && !rel.starts_with(&history_prefix) {
                let path = self.resolve_path(rel);
                if path.is_file() {
                    fs::remove_file(&path).map_err(|error| {
                        history_error(&path, format!("无法删除历史文件：{error}"))
                    })?;
                }
            }
        }
        // Prune directories absent from target, deepest first.
        let mut removed_dirs: Vec<&String> = current
            .dirs
            .keys()
            .filter(|dir| !target.dirs.contains_key(*dir))
            .collect();
        removed_dirs.sort_by(|a, b| b.cmp(a));
        for dir in removed_dirs {
            if dir == HISTORY_DIR_NAME || dir.starts_with(&history_prefix) {
                continue;
            }
            let path = self.resolve_path(dir);
            if path.is_dir()
                && fs::read_dir(&path).is_ok_and(|mut entries| entries.next().is_none())
            {
                fs::remove_dir(&path)
                    .map_err(|error| history_error(&path, format!("无法删除历史目录：{error}")))?;
            }
        }
        // Write files that differ from or are absent in the target state.
        for (rel, bytes) in &to_add_files {
            let Some(bytes) = bytes else {
                continue;
            };
            if rel.starts_with(&history_prefix) {
                continue;
            }
            let path = self.resolve_path(rel);
            crate::workspace::atomic_write(&path, bytes)?;
        }
        Ok(())
    }

    /// Map a tracked relative key (`projects/...` or `session.json`) to its
    /// real absolute location. Projects may live outside the app data
    /// directory (e.g. Documents/3D2Everything), so the keys are virtual.
    fn resolve_path(&self, rel: &str) -> PathBuf {
        if rel == "session.json" {
            return self.session_path.clone();
        }
        if rel == "projects" {
            return self.projects_root.clone();
        }
        if let Some(rest) = rel.strip_prefix("projects/") {
            return self
                .projects_root
                .join(rest.replace('/', std::path::MAIN_SEPARATOR_STR));
        }
        self.data_dir
            .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    /// Number of checkpoint files currently on disk (for tests/diagnostics).
    pub fn checkpoint_count(&self) -> usize {
        self.load().undo.len()
    }
}

/// Stable directory name for one projects root. The hash makes different
/// roots independent while the normalization keeps the same root mapped to
/// the same directory across launches.
fn root_history_key(root: &Path) -> String {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    #[allow(unused_mut)]
    let mut normalized = canonical.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        normalized = normalized.to_lowercase();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("root-{hash:016x}")
}

/// Older builds stored one history directly under `history/state.json`. Claim
/// it once for the first root opened after the upgrade, then use root-scoped
/// directories from then on.
fn migrate_legacy_history(history_root: &Path, history_dir: &Path) {
    let marker = history_root.join(".root-scoped");
    let legacy = history_root.join(HISTORY_STATE_FILE);
    let target = history_dir.join(HISTORY_STATE_FILE);
    if marker.exists() || target.exists() || !legacy.is_file() {
        return;
    }
    if fs::create_dir_all(history_dir).is_ok() && fs::copy(&legacy, &target).is_ok() {
        let _ = fs::write(marker, b"1");
    }
}

fn history_error(path: &Path, detail: impl Into<String>) -> CoreError {
    CoreError::WorkspaceSave {
        path: path.to_path_buf(),
        detail: detail.into(),
    }
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, CoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CoreError::WorkspaceRead {
            path: path.to_path_buf(),
            detail: error.to_string(),
        }),
    }
}

fn scan_dir_recursive(
    dir: &Path,
    rel_prefix: &str,
    delta: &mut FileDelta,
) -> Result<(), CoreError> {
    delta.dirs.insert(rel_prefix.to_owned(), true);
    let entries = fs::read_dir(dir).map_err(|error| CoreError::WorkspaceRead {
        path: dir.to_path_buf(),
        detail: error.to_string(),
    })?;
    let mut entries =
        entries
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| CoreError::WorkspaceRead {
                path: dir.to_path_buf(),
                detail: error.to_string(),
            })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Never follow symlinks or recurse into the history store itself.
        let file_type = entry
            .file_type()
            .map_err(|error| CoreError::WorkspaceRead {
                path: entry.path(),
                detail: error.to_string(),
            })?;
        let rel = format!("{rel_prefix}/{name}");
        if file_type.is_dir() {
            scan_dir_recursive(&entry.path(), &rel, delta)?;
        } else if file_type.is_file() {
            let bytes = fs::read(entry.path()).map_err(|error| CoreError::WorkspaceRead {
                path: entry.path(),
                detail: error.to_string(),
            })?;
            delta.files.insert(rel, Some(bytes));
        }
    }
    Ok(())
}

/// Reversible file difference from `from` to `to`: `Some(bytes)` restores
/// `to`'s content, `None` removes a path that did not exist in `to`.
fn diff_files(
    from: &BTreeMap<String, Option<Vec<u8>>>,
    to: &BTreeMap<String, Option<Vec<u8>>>,
) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    for (path, bytes) in from {
        if to.get(path) != Some(bytes) {
            out.insert(path.clone(), to.get(path).cloned().flatten());
        }
    }
    for path in to.keys() {
        if !from.contains_key(path) {
            out.insert(path.clone(), to[path].clone());
        }
    }
    out
}

fn diff_dirs(from: &BTreeMap<String, bool>, to: &BTreeMap<String, bool>) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for dir in from.keys().chain(to.keys()) {
        if from.get(dir) != to.get(dir) {
            out.insert(dir.clone(), to.get(dir).copied().unwrap_or(false));
        }
    }
    out
}

/// Apply a checkpoint delta to a full snapshot, producing the full target state.
fn apply_delta(current: &FileDelta, delta: &FileDelta) -> FileDelta {
    let mut target = current.clone();
    for (dir, exists) in &delta.dirs {
        if *exists {
            target.dirs.insert(dir.clone(), true);
        } else {
            target.dirs.remove(dir);
        }
    }
    for (path, bytes) in &delta.files {
        if let Some(bytes) = bytes {
            target.files.insert(path.clone(), Some(bytes.clone()));
        } else {
            target.files.remove(path);
        }
    }
    target
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SerializedState {
    format_version: u32,
    undo: Vec<SerializedCheckpoint>,
    redo: Vec<SerializedCheckpoint>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SerializedCheckpoint {
    before: SerializedDelta,
    after: SerializedDelta,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SerializedDelta {
    files: BTreeMap<String, Option<Vec<u8>>>,
    dirs: BTreeMap<String, bool>,
}

fn encode_checkpoint(checkpoint: &Checkpoint) -> SerializedCheckpoint {
    SerializedCheckpoint {
        before: encode_delta(&checkpoint.before),
        after: encode_delta(&checkpoint.after),
    }
}

fn encode_delta(delta: &FileDelta) -> SerializedDelta {
    SerializedDelta {
        files: delta.files.clone(),
        dirs: delta.dirs.clone(),
    }
}

fn decode_checkpoint(checkpoint: SerializedCheckpoint) -> Checkpoint {
    Checkpoint {
        before: decode_delta(checkpoint.before),
        after: decode_delta(checkpoint.after),
    }
}

fn decode_delta(delta: SerializedDelta) -> FileDelta {
    FileDelta {
        files: delta.files,
        dirs: delta.dirs,
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;

    #[test]
    fn bytes_survive_checkpoint_roundtrip() {
        let mut delta = FileDelta::default();
        delta
            .files
            .insert("a".to_owned(), Some(vec![0, 1, 255, 128]));
        let mut before = delta.clone();
        before.files.insert("b".to_owned(), Some(vec![9]));
        let checkpoint = Checkpoint {
            before,
            after: delta.clone(),
        };
        let mut history = History::new();
        history.record(checkpoint);
        let serialized = SerializedState {
            format_version: HISTORY_FORMAT_VERSION,
            undo: history.undo.iter().map(encode_checkpoint).collect(),
            redo: Vec::new(),
        };
        let json = serde_json::to_vec(&serialized).unwrap();
        let decoded: SerializedState = serde_json::from_slice(&json).unwrap();
        let restored: Vec<Checkpoint> = decoded.undo.into_iter().map(decode_checkpoint).collect();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].before.files.get("b"), Some(&Some(vec![9])));
        assert_eq!(restored[0].after, delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_bounds_entries_and_clears_redo_on_new_mutation() {
        let mut history = History::new();
        assert!(!history.can_undo());
        assert!(!history.can_redo());
        assert_eq!(history.pop_undo().unwrap_err().code(), "undo_stack_empty");
        assert_eq!(history.pop_redo().unwrap_err().code(), "redo_stack_empty");

        let mut before = FileDelta::default();
        before
            .files
            .insert("projects/a/project.json".to_owned(), Some(b"0".to_vec()));
        for i in 0..MAX_HISTORY_ENTRIES + 5 {
            let mut after = FileDelta::default();
            after.files.insert(
                "projects/a/project.json".to_owned(),
                Some(format!("{i}").into_bytes()),
            );
            history.record(Checkpoint {
                before: before.clone(),
                after: after.clone(),
            });
            before = after;
        }
        assert_eq!(history.undo.len(), MAX_HISTORY_ENTRIES);
        assert!(!history.can_redo());
    }
}
