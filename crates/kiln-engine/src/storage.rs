//! Where job outputs and step-cache entries are kept.
//!
//! Every method exchanges directories: the engine stages what it stores in a
//! directory of its own, and reads what it gets back from a directory that
//! the storage provides. A remote implementation (the runner, ADR-0010)
//! downloads into or uploads from those directories; [`LocalStorage`] keeps
//! them on this machine.

use std::path::{Path, PathBuf};
use std::{fmt, fs, io, thread};

use crate::files;

/// Why a storage request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError {
    /// Whether trying later may work.
    pub kind: StorageErrorKind,
    /// What failed, for people.
    pub message: String,
}

/// Whether a storage failure may pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StorageErrorKind {
    /// The storage couldn't be reached or was busy, after the storage's own
    /// retries: trying later may work.
    Unavailable,
    /// Anything else, such as a full disk or a bad download: trying again
    /// won't help.
    Failed,
}

impl StorageError {
    /// A failure trying later may get past.
    pub fn unavailable(message: impl Into<String>) -> StorageError {
        StorageError {
            kind: StorageErrorKind::Unavailable,
            message: message.into(),
        }
    }

    /// A failure trying again won't help with.
    pub fn failed(message: impl Into<String>) -> StorageError {
        StorageError {
            kind: StorageErrorKind::Failed,
            message: message.into(),
        }
    }

    /// The same error with `what` in front: `<what>: <message>`.
    #[must_use]
    pub fn context(self, what: impl fmt::Display) -> StorageError {
        StorageError {
            message: format!("{what}: {}", self.message),
            ..self
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(e: io::Error) -> Self {
        StorageError::failed(e.to_string())
    }
}

/// Keeps job outputs and step-cache entries. Called from several threads.
/// A remote storage retries what may pass (a busy server) itself; the
/// engine doesn't.
pub trait Storage: Send + Sync {
    /// The outputs of a finished job of this run, or `None` if it had none.
    fn outputs(&self, job: &str) -> Result<Option<PathBuf>, StorageError>;

    /// Stores this job's outputs from `staged`, a directory laid out like the
    /// workspace. The storage may move `staged` away.
    fn put_outputs(&self, job: &str, staged: &Path) -> Result<(), StorageError>;

    /// The outputs stored under a step cache key, or `None` on a miss. The
    /// directory exists and is laid out like the workspace.
    fn cache_get(&self, key: &str) -> Result<Option<PathBuf>, StorageError>;

    /// Stores a step's outputs from `staged` under `key`. When the key is
    /// already stored, the stored entry wins. The storage may move `staged`
    /// away.
    fn cache_put(&self, key: &str, staged: &Path) -> Result<(), StorageError>;

    /// A dependency cache entry: the one stored under `key`, else the
    /// newest of `family`. Returns its directory (one subdirectory or file
    /// per path, `p0`, `p1`, …) and whether it is `key`'s.
    fn deps_get(&self, family: &str, key: &str) -> Result<Option<(PathBuf, bool)>, StorageError>;

    /// Stores a dependency cache entry from `staged` under `key`, in
    /// `family`. When the key is already stored, the stored entry wins. The
    /// storage may move `staged` away.
    fn deps_put(&self, family: &str, key: &str, staged: &Path) -> Result<(), StorageError>;
}

/// Storage on this machine (docs/design/execution.md): a run's outputs in
/// `<run dir>/outputs/<job>/` (with [`kiln_pipeline::path_name`]), step-cache entries in
/// `<state dir>/steps/<key>/outputs/`, and dependency caches in
/// `<state dir>/deps/<family>/<key>/entry/`, only the newest of a family
/// kept. Entries are marked complete by a `done` file.
#[derive(Debug, Clone)]
pub struct LocalStorage {
    state_dir: PathBuf,
    run_dir: PathBuf,
}

impl LocalStorage {
    /// Storage for the run in `run_dir`, with the step cache in `state_dir`.
    pub fn new(state_dir: &Path, run_dir: &Path) -> LocalStorage {
        LocalStorage {
            state_dir: state_dir.to_path_buf(),
            run_dir: run_dir.to_path_buf(),
        }
    }

    fn entry(&self, key: &str) -> PathBuf {
        self.state_dir.join("steps").join(key)
    }
}

impl Storage for LocalStorage {
    fn outputs(&self, job: &str) -> Result<Option<PathBuf>, StorageError> {
        let dir = self
            .run_dir
            .join("outputs")
            .join(kiln_pipeline::path_name(job));
        Ok(dir.is_dir().then_some(dir))
    }

    fn put_outputs(&self, job: &str, staged: &Path) -> Result<(), StorageError> {
        let dest = self
            .run_dir
            .join("outputs")
            .join(kiln_pipeline::path_name(job));
        let _ = fs::remove_dir_all(&dest);
        move_dir(staged, &dest)
    }

    fn cache_get(&self, key: &str) -> Result<Option<PathBuf>, StorageError> {
        let entry = self.entry(key);
        if !entry.join("done").exists() {
            return Ok(None);
        }
        let outputs = entry.join("outputs");
        fs::create_dir_all(&outputs)?;
        Ok(Some(outputs))
    }

    fn cache_put(&self, key: &str, staged: &Path) -> Result<(), StorageError> {
        put_entry(&self.entry(key), "outputs", staged)
    }

    fn deps_get(&self, family: &str, key: &str) -> Result<Option<(PathBuf, bool)>, StorageError> {
        let dir = self.state_dir.join("deps").join(family);
        let exact = dir.join(key);
        if exact.join("done").exists() {
            return Ok(Some((exact.join("entry"), true)));
        }
        let Ok(found) = fs::read_dir(&dir) else {
            return Ok(None);
        };
        let newest = found
            .flatten()
            .filter_map(|e| {
                let t = e.path().join("done").metadata().ok()?.modified().ok()?;
                Some((t, e.path()))
            })
            .max();
        Ok(newest.map(|(_, p)| (p.join("entry"), false)))
    }

    fn deps_put(&self, family: &str, key: &str, staged: &Path) -> Result<(), StorageError> {
        let dir = self.state_dir.join("deps").join(family);
        put_entry(&dir.join(key), "entry", staged)?;
        // Only the newest entry of a family is ever restored.
        for e in fs::read_dir(&dir)?.flatten() {
            let name = e.file_name();
            if name != key && !name.to_string_lossy().contains(".tmp-") {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        Ok(())
    }
}

/// Puts `staged` at `<entry>/<name>` and marks it done, unless the entry is
/// already done. The entry is built beside its final place and renamed in,
/// so it becomes visible atomically.
fn put_entry(entry: &Path, name: &str, staged: &Path) -> Result<(), StorageError> {
    if entry.join("done").exists() {
        return Ok(());
    }
    let tmp = entry.with_extension(format!(
        "tmp-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let _ = fs::remove_dir_all(&tmp);
    let built = (|| -> Result<(), StorageError> {
        fs::create_dir_all(&tmp)?;
        move_dir(staged, &tmp.join(name))?;
        fs::write(tmp.join("done"), "")?;
        Ok(fs::rename(&tmp, entry)?)
    })();
    if built.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    built
}

/// Moves a directory, copying it when a rename isn't possible (another
/// file system).
fn move_dir(from: &Path, to: &Path) -> Result<(), StorageError> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    files::copy_entry(from, to)?;
    let _ = fs::remove_dir_all(from);
    Ok(())
}
