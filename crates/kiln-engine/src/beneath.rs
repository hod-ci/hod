//! File access inside the directories a job's container can change: the
//! workspace, `$KILN_OUTPUTS` and `$KILN_STEPS`. The engine runs on the
//! runner's host, and these are bind mounts, so a step can put a link in
//! them (`ln -s / x`, `ln -s /proc/self/environ $KILN_OUTPUTS/v`) for the
//! engine to follow when it reads outputs, stages `files:` or restores
//! caches. Every path here is resolved beneath its root: a link that stays
//! inside the root is followed, one that leaves it is an error, the same
//! rule as for components (docs/design/components.md). The check is part of
//! each open ([`cap_std`]: `openat2(RESOLVE_BENEATH)` on Linux, a walk with
//! `O_NOFOLLOW` elsewhere), so a step still running can't swap a directory
//! for a link between a check and the open.
//!
//! A root is the bind mount's own directory, made by the engine where no
//! container can replace it. Paths are given as host paths under it.
//!
//! Not here: archives (`kiln-runner`'s `archive` already keeps links as
//! links and refuses to unpack through them), paths outside the workspace
//! (`docker cp`'s business), and `cache.inputs` hashing, which doesn't
//! follow links and at worst hashes the wrong file into a key.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions};

#[cfg(test)]
mod tests;

/// Opens the root directory itself.
fn open_root(root: &Path) -> io::Result<Dir> {
    Dir::open_ambient_dir(root, cap_std::ambient_authority())
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", root.display())))
}

/// `path` relative to `root`, `.` for the root itself.
fn relative<'a>(root: &Path, path: &'a Path) -> io::Result<&'a Path> {
    let rel = path.strip_prefix(root).map_err(|_| {
        io::Error::other(format!("{} isn't under {}", path.display(), root.display()))
    })?;
    Ok(if rel.as_os_str().is_empty() {
        Path::new(".")
    } else {
        rel
    })
}

/// Whether `e` is cap-std refusing a path that leads out of its root.
pub(crate) fn is_escape(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
        && (e.to_string().contains("outside of the filesystem") || e.to_string().contains(ESCAPES))
}

/// What an escape is called in messages.
/// Absolute targets count as leaving, wherever they point (as with
/// `RESOLVE_BENEATH` and Go's `os.Root`): in a container they name the
/// container's paths, which aren't the host's.
pub(crate) const ESCAPES: &str = "a symlink leads outside the job's directory (only relative links that stay inside are followed)";

/// Names the path in `e`, and says what an escape means. An error already
/// explained (deeper in a tree, so naming the entry) is kept.
fn explain(e: io::Error, rel: &Path) -> io::Error {
    if e.kind() == io::ErrorKind::PermissionDenied
        && e.to_string().contains("outside of the filesystem")
    {
        io::Error::new(e.kind(), format!("{}: {ESCAPES}", rel.display()))
    } else {
        e
    }
}

/// `name` under `rel`, without a leading `./` for the root itself.
fn child(rel: &Path, name: &std::ffi::OsStr) -> PathBuf {
    if rel == Path::new(".") {
        PathBuf::from(name)
    } else {
        rel.join(name)
    }
}

/// Runs `f` on the root and `path` relative to it, explaining escapes.
fn within<T>(
    root: &Path,
    path: &Path,
    f: impl FnOnce(&Dir, &Path) -> io::Result<T>,
) -> io::Result<T> {
    let dir = open_root(root)?;
    let rel = relative(root, path)?;
    f(&dir, rel).map_err(|e| explain(e, rel))
}

/// What is at `path`, without following a link there (but following ones in
/// its parents that stay beneath `root`).
pub(crate) fn symlink_metadata(root: &Path, path: &Path) -> io::Result<cap_std::fs::Metadata> {
    within(root, path, |dir, rel| dir.symlink_metadata(rel))
}

/// Options to open a file a step may have made for reading: without
/// blocking, so a FIFO there (`mkfifo $KILN_OUTPUTS/v`) is refused as not a
/// regular file instead of hanging the engine in `open`. Reads from a
/// regular file never block anyway.
fn read_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    opts
}

/// Opens the regular file at `path` for reading. A link at `path` is
/// followed if it stays beneath `root`.
pub(crate) fn open(root: &Path, path: &Path) -> io::Result<fs::File> {
    within(root, path, |dir, rel| {
        let file = dir.open_with(rel, &read_options())?.into_std();
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} isn't a regular file", rel.display()),
            ));
        }
        Ok(file)
    })
}

/// Reads the regular file at `path`, at most `max` bytes, and its length:
/// a file over `max` is told by its length without being read whole.
pub(crate) fn read_limited(root: &Path, path: &Path, max: usize) -> io::Result<(Vec<u8>, u64)> {
    let file = open(root, path)?;
    let len = file.metadata()?.len();
    let mut raw = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(file, u64::try_from(max).unwrap_or(u64::MAX)),
        &mut raw,
    )?;
    Ok((raw, len))
}

/// Writes `contents` to `path`, creating or truncating it.
pub(crate) fn write(root: &Path, path: &Path, contents: &[u8]) -> io::Result<()> {
    within(root, path, |dir, rel| dir.write(rel, contents))
}

/// Creates `path` and its missing parents.
pub(crate) fn create_dir_all(root: &Path, path: &Path) -> io::Result<()> {
    within(root, path, |dir, rel| dir.create_dir_all(rel))
}

/// Removes whatever is at `path`: a tree, a file or a link (not what it
/// points at). Nothing there is fine.
pub(crate) fn remove_all(root: &Path, path: &Path) -> io::Result<()> {
    within(root, path, |dir, rel| match dir.symlink_metadata(rel) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => dir.remove_dir_all(rel),
        Ok(_) => dir.remove_file_or_symlink(rel),
    })
}

/// Copies the file, link or tree at `src`, beneath `root`, to `dst`, a path
/// no container can change (a stage directory). Links in the copied tree are
/// copied as links, as [`crate::files::copy_entry`] does; links in `src`'s
/// parents are followed beneath `root`. Modes and files' modification times
/// are kept.
pub(crate) fn copy_out(root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    within(root, src, |dir, rel| {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        out(dir, rel, dst)
    })
}

/// Copies one entry `rel` of `dir` to `dst`.
fn out(dir: &Dir, rel: &Path, dst: &Path) -> io::Result<()> {
    let meta = dir.symlink_metadata(rel)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = dir.read_link_contents(rel)?;
        link(&target, dst)
    } else if kind.is_dir() {
        // Not following a link swapped in since: it would be copied as
        // its target's tree.
        let sub = dir.open_dir_nofollow(rel)?;
        fs::create_dir_all(dst)?;
        for entry in sub.entries()? {
            let name = entry?.file_name();
            out(&sub, Path::new(&name), &dst.join(&name))
                .map_err(|e| explain(e, &child(rel, &name)))?;
        }
        Ok(())
    } else if kind.is_file() {
        let mut opts = read_options();
        opts.follow(FollowSymlinks::No);
        let mut from = dir.open_with(rel, &opts)?.into_std();
        let m = from.metadata()?;
        if !m.is_file() {
            return Err(io::Error::other(format!(
                "{} changed while copying",
                rel.display()
            )));
        }
        let mut to = fs::File::create(dst)?;
        io::copy(&mut from, &mut to)?;
        to.set_permissions(m.permissions())?;
        to.set_modified(m.modified()?)
    } else {
        // Sockets, FIFOs and devices aren't files a job keeps.
        Ok(())
    }
}

/// Makes `dst` a link to `target`, replacing what is there.
fn link(target: &Path, dst: &Path) -> io::Result<()> {
    let _ = fs::remove_file(dst);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, dst)
    }
    #[cfg(not(unix))]
    {
        fs::write(dst, target.to_string_lossy().as_bytes())
    }
}

/// Copies the file, link or tree at `src`, a path no container can change,
/// to `dst` beneath `root`, creating parent directories. Nothing is written
/// through a link that leaves `root`; one that stays beneath it is followed,
/// as [`crate::files::copy_entry`] would. Modes and files' modification
/// times are kept.
pub(crate) fn copy_in(src: &Path, root: &Path, dst: &Path) -> io::Result<()> {
    within(root, dst, |dir, rel| {
        if let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
            dir.create_dir_all(parent)?;
        }
        into(src, dir, rel)
    })
}

/// Copies `src` to `rel` beneath `dir`.
fn into(src: &Path, dir: &Dir, rel: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    if meta.is_dir() {
        // A link already there (committed, or a step's) is followed if it
        // stays beneath the root: `metadata` resolves it beneath, and the
        // entries below are resolved the same way.
        match dir.symlink_metadata(rel) {
            Ok(m) if m.file_type().is_symlink() => {
                if !dir.metadata(rel)?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "{} is a link to something other than a directory",
                            rel.display()
                        ),
                    ));
                }
            }
            _ => dir.create_dir_all(rel)?,
        }
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let rel = child(rel, &entry.file_name());
            into(&entry.path(), dir, &rel).map_err(|e| explain(e, &rel))?;
        }
        Ok(())
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        match dir.remove_file_or_symlink(rel) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        #[cfg(unix)]
        {
            dir.symlink_contents(target, rel)
        }
        #[cfg(not(unix))]
        {
            dir.write(rel, target.to_string_lossy().as_bytes())
        }
    } else {
        let mut from = fs::File::open(src)?;
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        let mut to = dir.open_with(rel, &opts)?.into_std();
        io::copy(&mut from, &mut to)?;
        to.set_permissions(meta.permissions())?;
        to.set_modified(meta.modified()?)
    }
}

/// A path under a root: where a step's outputs or exports are.
#[derive(Debug, Clone)]
pub(crate) struct Beneath {
    /// The bind mount's directory.
    pub root: PathBuf,
    /// The path, under `root`.
    pub path: PathBuf,
}

impl Beneath {
    /// `path` itself as the root.
    pub(crate) fn root(path: &Path) -> Beneath {
        Beneath {
            root: path.to_path_buf(),
            path: path.to_path_buf(),
        }
    }

    /// `name` under this path.
    pub(crate) fn join(&self, name: impl AsRef<Path>) -> Beneath {
        Beneath {
            root: self.root.clone(),
            path: self.path.join(name),
        }
    }
}
