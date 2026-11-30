//! Workspaces and file trees: copying sources and job files, matching input
//! globs, and hashing file contents.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use kiln_cel::paths::Pattern;
use kiln_git::gix;
use sha2::{Digest, Sha256};

/// The files a run starts from: a directory and the paths in it to copy into
/// every job's workspace.
#[derive(Debug, Clone)]
pub struct Source {
    /// The repository root.
    pub root: PathBuf,
    /// Files to copy, relative to `root`.
    pub files: Vec<PathBuf>,
    /// The repository's git directory, mounted read-only in containers.
    pub git_dir: Option<PathBuf>,
}

impl Source {
    /// The working tree of the git repository at `root`: tracked files plus
    /// untracked files that aren't ignored, as they are on disk now, so a
    /// local run tests uncommitted changes too. Deleted files are left out.
    /// As `git ls-files --cached --others --exclude-standard`, through
    /// gitoxide: the runner has no git binary (KIL-89).
    pub fn from_git(root: &Path) -> io::Result<Source> {
        let fail = |what: &str, e: &(dyn std::error::Error + 'static)| {
            io::Error::other(format!(
                "{what} in {}: {}",
                root.display(),
                kiln_git::describe(e)
            ))
        };
        // Not from `GIT_DIR`: the runner lists checkouts Kiln made, and a
        // GIT_DIR it inherited mustn't pick another repository. `kiln local run`
        // finds `root` through kiln_git::Local, which does honour it.
        let repo = gix::discover(root).map_err(|e| fail("opening the git repository", &e))?;
        let Some(workdir) = repo.workdir() else {
            return Err(io::Error::other(format!(
                "{} is a bare git repository",
                root.display()
            )));
        };
        // Paths come relative to `root`, which may be below the top.
        let prefix = root
            .canonicalize()?
            .strip_prefix(workdir.canonicalize()?)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let index = repo
            .index_or_empty()
            .map_err(|e| fail("reading the index", &e))?;
        let mut all: Vec<PathBuf> = index
            .entries()
            .iter()
            .filter_map(|e| path(e.path(&index)))
            .collect();
        let options = repo
            .dirwalk_options()
            .map_err(|e| fail("listing files", &e))?
            .emit_untracked(gix::dir::walk::EmissionMode::Matching)
            .emit_ignored(None)
            .emit_tracked(false)
            .emit_pruned(false)
            .emit_empty_directories(false)
            .recurse_repositories(false);
        let mut untracked = gix::dir::walk::delegate::Collect::default();
        repo.dirwalk(
            &index,
            None::<&str>,
            &std::sync::atomic::AtomicBool::new(false),
            options,
            &mut untracked,
        )
        .map_err(|e| fail("listing files", &e))?;
        all.extend(
            untracked
                .unorded_entries
                .iter()
                .filter(|(e, _)| e.status == gix::dir::entry::Status::Untracked)
                .filter_map(|(e, _)| path(e.rela_path.as_ref())),
        );
        let mut files: Vec<PathBuf> = all
            .into_iter()
            .filter_map(|p| p.strip_prefix(&prefix).ok().map(Path::to_path_buf))
            .filter(|p| !p.as_os_str().is_empty() && root.join(p).symlink_metadata().is_ok())
            .collect();
        files.sort();
        files.dedup();
        let git_dir = repo.git_dir().canonicalize().ok();
        Ok(Source {
            root: root.to_path_buf(),
            files,
            git_dir,
        })
    }

    /// Every file under `root`, skipping `.git`. For directories that aren't
    /// git repositories.
    pub fn from_dir(root: &Path) -> io::Result<Source> {
        let files = walk(root)?;
        Ok(Source {
            root: root.to_path_buf(),
            files,
            git_dir: None,
        })
    }

    /// Copies the source files into `dest`.
    pub fn copy_to(&self, dest: &Path) -> io::Result<()> {
        for f in &self.files {
            copy_entry(&self.root.join(f), &dest.join(f))?;
        }
        Ok(())
    }

    /// Copies the source as it is now into `dir`: the files into
    /// `dir/source`, the git directory into `dir/git`. Every job of a local
    /// run starts from the copy, so edits made while it runs don't reach
    /// later jobs. A file deleted since the source was listed is left out.
    ///
    /// Copying the git directory can fail (a reftable worktree, a full
    /// disk); the copy then keeps the original git directory, and the second
    /// value says why.
    pub fn snapshot(&self, dir: &Path) -> io::Result<(Source, Option<String>)> {
        let root = dir.join("source");
        fs::create_dir_all(&root)?;
        let mut files = Vec::with_capacity(self.files.len());
        for f in &self.files {
            match copy_entry(&self.root.join(f), &root.join(f)) {
                Ok(()) => files.push(f.clone()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", f.display()))),
            }
        }
        let mut warning = None;
        let git_dir = match &self.git_dir {
            None => None,
            Some(git) => {
                let copy = dir.join("git");
                match snapshot_git(git, &copy) {
                    Ok(()) => Some(copy),
                    Err(e) => {
                        let _ = fs::remove_dir_all(&copy);
                        warning = Some(format!(
                            "couldn't copy {}, so jobs see it as it is when they start: {e}",
                            git.display()
                        ));
                        Some(git.clone())
                    }
                }
            }
        };
        Ok((
            Source {
                root,
                files,
                git_dir,
            },
            warning,
        ))
    }
}

/// A repository path as a file system path. They always convert on Unix,
/// where any bytes make a path.
fn path(p: &gix::bstr::BStr) -> Option<PathBuf> {
    gix::path::from_bstr(p)
        .ok()
        .map(std::borrow::Cow::into_owned)
}

/// Copies the repository whose git directory is `git_dir` to `dest`: its
/// common directory as it is, with objects hard-linked (they never change;
/// copied when links fail, as across file systems), so refs, config, `HEAD`,
/// the index and submodules' git directories look as they did, whatever the
/// ref storage. A linked worktree's own `HEAD` and index replace the main
/// worktree's.
fn snapshot_git(git_dir: &Path, dest: &Path) -> Result<(), String> {
    let common = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => git_dir
            .join(rel.trim())
            .canonicalize()
            .map_err(|e| format!("{}: {e}", git_dir.join("commondir").display()))?,
        Err(_) => git_dir.to_path_buf(),
    };
    let worktree = common != git_dir;
    if worktree && git_dir.join("reftable").exists() {
        // Its HEAD is in reftable tables shared with the main worktree's.
        return Err("a reftable worktree's refs can't be copied apart".into());
    }
    copy_git_tree(&common, dest, Part::GitDir).map_err(|e| format!("{}: {e}", common.display()))?;
    if worktree {
        let mut names = vec!["HEAD".to_string(), "index".to_string()];
        // A split index keeps most entries in sharedindex.<hash>.
        if let Ok(entries) = fs::read_dir(git_dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("sharedindex.") {
                    names.push(name);
                }
            }
        }
        let _ = fs::remove_file(dest.join("index"));
        for name in names.iter().chain([&"modules".to_string()]) {
            let src = git_dir.join(name);
            if src.exists() {
                let _ = fs::remove_dir_all(dest.join(name));
                copy_entry(&src, &dest.join(name))
                    .map_err(|e| format!("{}: {e}", src.display()))?;
            }
        }
    }
    Ok(())
}

/// What a directory [`copy_git_tree`] copies is, so that `objects` and
/// `worktrees` are only special as a git directory's own (not as a branch
/// named `objects/x` under `refs`, or its reflog under `logs`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// A git directory: the common directory, or a submodule's.
    GitDir,
    /// Under a git directory's `objects`: hard-linked.
    Objects,
    /// Under a git directory's `modules`: submodules' git directories, at
    /// their paths.
    Modules,
    /// Anything else in a git directory: copied.
    Other,
}

/// Copies the git directory tree `src` to `dst`. Other worktrees' state and
/// lock files are left out; files under `objects` are hard links.
fn copy_git_tree(src: &Path, dst: &Path, part: Part) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let (from, to) = (entry.path(), dst.join(&name));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let sub = match part {
                Part::GitDir if name == "worktrees" => continue,
                Part::GitDir if name == "objects" => Part::Objects,
                Part::GitDir if name == "modules" => Part::Modules,
                Part::Modules if from.join("HEAD").is_file() => Part::GitDir,
                Part::Modules => Part::Modules,
                Part::Objects => Part::Objects,
                Part::GitDir | Part::Other => Part::Other,
            };
            copy_git_tree(&from, &to, sub)?;
        } else if kind.is_symlink() {
            copy_entry(&from, &to)?;
        } else if kind.is_file() {
            if name.to_string_lossy().ends_with(".lock") {
                continue;
            }
            if !(part == Part::Objects && fs::hard_link(&from, &to).is_ok()) {
                copy_entry(&from, &to)?;
            }
        }
        // Sockets and the like (fsmonitor's) aren't repository state.
    }
    if part == Part::GitDir {
        absolute_alternates(&src.join("objects"), &dst.join("objects"))?;
    }
    Ok(())
}

/// Rewrites the copy's `objects/info/alternates` so that relative paths,
/// which are relative to the original's `objects`, still lead there, as
/// `git clone --local` does.
fn absolute_alternates(src_objects: &Path, dst_objects: &Path) -> io::Result<()> {
    let file = dst_objects.join("info").join("alternates");
    let Ok(text) = fs::read_to_string(&file) else {
        return Ok(());
    };
    let fixed: Vec<String> = text
        .lines()
        .map(|l| {
            let path = Path::new(l.trim());
            if l.trim().is_empty() || l.starts_with('#') || path.is_absolute() {
                l.to_string()
            } else {
                src_objects.join(path).to_string_lossy().into_owned()
            }
        })
        .collect();
    // A fresh file, not the hard link's inode: the original stays as it is.
    let _ = fs::remove_file(&file);
    fs::write(&file, fixed.join("\n") + "\n")
}

/// Every file (and symlink) under `root`, relative and sorted, skipping `.git`.
pub fn walk(root: &Path) -> io::Result<Vec<PathBuf>> {
    fn go(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(root.join(rel))? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let path = rel.join(&name);
            if entry.file_type()?.is_dir() {
                go(root, &path, out)?;
            } else {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    if root.is_dir() {
        go(root, Path::new(""), &mut out)?;
    }
    out.sort();
    Ok(out)
}

/// Copies a file, symlink or directory tree from `src` to `dst`, creating
/// parent directories. Permissions and files' modification times are kept:
/// build tools such as cargo and make decide what to rebuild by them, so a
/// restored dependency cache would otherwise look out of date.
pub fn copy_entry(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_entry(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        let _ = fs::remove_file(dst);
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, dst)?;
        #[cfg(not(unix))]
        fs::copy(src, dst)
            .map(|_| ())
            .or_else(|_| fs::write(dst, target.to_string_lossy().as_bytes()))?;
    } else {
        fs::copy(src, dst)?;
        // Opening read-only is enough: the owner may set a file's times.
        fs::File::open(dst)?.set_modified(meta.modified()?)?;
    }
    Ok(())
}

/// A relative path from the pipeline (`dist/`, `web/out`), checked to stay
/// inside the workspace.
pub fn relative(path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path.trim_end_matches('/'));
    if path.is_empty()
        || p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(format!(
            "{path:?} must be a relative path inside the workspace"
        ));
    }
    Ok(p.to_path_buf())
}

/// Matches `cache.inputs` patterns against workspace files, with the rules
/// of [`kiln_cel::paths::Pattern`].
pub struct Inputs {
    patterns: Vec<Pattern>,
}

impl Inputs {
    /// Compiles the patterns.
    pub fn new(patterns: &[String]) -> Result<Inputs, String> {
        let patterns = patterns
            .iter()
            .map(|p| Pattern::new(p).map_err(|e| format!("cache input {p:?}: {e}")))
            .collect::<Result<_, String>>()?;
        Ok(Inputs { patterns })
    }

    /// Hashes each pattern and the paths and contents of the files it matches
    /// in `workspace`, in a stable order.
    pub fn hash(&self, workspace: &Path, h: &mut Sha256) -> io::Result<()> {
        let files = walk(workspace)?;
        for pattern in &self.patterns {
            h.update(format!("input {}\n", pattern.as_str()));
            for f in &files {
                if pattern.matches(f) {
                    h.update(format!("{}\n", slash(f)));
                    hash_file(&workspace.join(f), h)?;
                }
            }
        }
        Ok(())
    }
}

/// Hashes every file under `root` (paths and contents).
pub fn hash_tree(root: &Path, h: &mut Sha256) -> io::Result<()> {
    for f in walk(root)? {
        h.update(format!("{}\n", slash(&f)));
        hash_file(&root.join(f), h)?;
    }
    Ok(())
}

/// Hashes one file's contents, or a symlink's target, into `h`, streamed.
pub(crate) fn hash_file(path: &Path, h: &mut Sha256) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        h.update(format!(
            "symlink {}\n",
            fs::read_link(path)?.to_string_lossy()
        ));
    } else {
        let mut file_hash = Sha256::new();
        let mut file = fs::File::open(path)?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = io::Read::read(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            file_hash.update(&buf[..n]);
        }
        h.update(file_hash.finalize());
    }
    Ok(())
}

/// A relative path with `/` separators, for hashing the same on every OS.
fn slash(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
