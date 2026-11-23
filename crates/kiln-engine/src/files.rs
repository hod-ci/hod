//! Workspaces and file trees: copying sources and outputs, matching input
//! globs, and hashing file contents.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use globset::{GlobBuilder, GlobMatcher};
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
    pub fn from_git(root: &Path) -> io::Result<Source> {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git ls-files in {}: {}",
                root.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let mut files: Vec<PathBuf> = out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
            .filter(|p| root.join(p).symlink_metadata().is_ok())
            .collect();
        files.sort();
        files.dedup();
        let git_dir = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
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
    /// Copying the git directory can fail (no `git`, a broken repository);
    /// the copy then keeps the original git directory, and the second value
    /// says why.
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

/// Copies the repository whose git directory is `git_dir` to `dest`: a local
/// mirror clone (objects are hard links on the same file system), with the
/// original's config, `HEAD`, index and submodules' git directories, so
/// remotes, the current branch, `git status` and submodules look as they
/// did. A worktree's own `HEAD` and index are used.
fn snapshot_git(git_dir: &Path, dest: &Path) -> Result<(), String> {
    let git = |args: &[&std::ffi::OsStr]| -> Result<String, String> {
        let out = Command::new("git")
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let in_dir = |dir: &Path, args: &[&str]| {
        let mut all: Vec<&std::ffi::OsStr> = vec!["--git-dir".as_ref(), dir.as_os_str()];
        all.extend(args.iter().map(|a| std::ffi::OsStr::new(*a)));
        git(&all)
    };
    let common = PathBuf::from(in_dir(
        git_dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    // The copied config names the original's ref storage, so the clone must
    // use the same one.
    let reftable = in_dir(&common, &["config", "--get", "extensions.refstorage"])
        .is_ok_and(|f| f.eq_ignore_ascii_case("reftable"));
    let clone = |how: &str| {
        let mut args: Vec<&std::ffi::OsStr> =
            vec!["clone".as_ref(), "--mirror".as_ref(), how.as_ref()];
        if reftable {
            args.push("--ref-format=reftable".as_ref());
        }
        args.extend(["--quiet".as_ref(), common.as_os_str(), dest.as_os_str()]);
        git(&args)
    };
    // Hard links fail across file systems, and git doesn't fall back to
    // copying by itself.
    if clone("--local").is_err() {
        let _ = fs::remove_dir_all(dest);
        clone("--no-hardlinks")?;
    }
    // HEAD through git, not as a file: with reftable the file is a stub.
    match in_dir(git_dir, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(name) => in_dir(dest, &["symbolic-ref", "HEAD", &name])?,
        Err(_) => {
            let sha = in_dir(git_dir, &["rev-parse", "--verify", "-q", "HEAD"])?;
            in_dir(dest, &["update-ref", "--no-deref", "HEAD", &sha])?
        }
    };
    let copy = |from: &Path, name: &str| -> Result<(), String> {
        let src = from.join(name);
        if src.exists() {
            copy_entry(&src, &dest.join(name)).map_err(|e| format!("{}: {e}", src.display()))?;
        }
        Ok(())
    };
    copy(&common, "config")?;
    copy(git_dir, "index")?;
    // A split index keeps most entries in sharedindex.<hash>.
    if let Ok(entries) = fs::read_dir(git_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("sharedindex.") {
                copy(git_dir, &name)?;
            }
        }
    }
    // Submodules' `.git` files point into the git directory's `modules`.
    let modules = if git_dir.join("modules").is_dir() {
        git_dir
    } else {
        &common
    };
    copy(modules, "modules")?;
    Ok(())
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

/// Matches `cache.inputs` patterns against workspace files. `*` and `?` stay
/// within one path segment, `**` crosses segments, and a pattern naming a
/// directory (`proto`, `proto/`) matches every file under it.
pub struct Inputs {
    patterns: Vec<(String, GlobMatcher)>,
}

impl Inputs {
    /// Compiles the patterns.
    pub fn new(patterns: &[String]) -> Result<Inputs, String> {
        let patterns = patterns
            .iter()
            .map(|p| {
                let trimmed = p.trim_end_matches('/');
                let glob = GlobBuilder::new(trimmed)
                    .literal_separator(true)
                    .build()
                    .map_err(|e| format!("cache input {p:?}: {e}"))?;
                Ok((p.clone(), glob.compile_matcher()))
            })
            .collect::<Result<_, String>>()?;
        Ok(Inputs { patterns })
    }

    /// Hashes each pattern and the paths and contents of the files it matches
    /// in `workspace`, in a stable order.
    pub fn hash(&self, workspace: &Path, h: &mut Sha256) -> io::Result<()> {
        let files = walk(workspace)?;
        for (pattern, m) in &self.patterns {
            h.update(format!("input {pattern}\n"));
            for f in &files {
                let matched = f
                    .ancestors()
                    .filter(|a| !a.as_os_str().is_empty())
                    .any(|a| m.is_match(a));
                if matched {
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

fn hash_file(path: &Path, h: &mut Sha256) -> io::Result<()> {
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
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn digest(inputs: &[&str], ws: &Path) -> Vec<u8> {
        let inputs =
            Inputs::new(&inputs.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        let mut h = Sha256::new();
        inputs.hash(ws, &mut h).unwrap();
        h.finalize().to_vec()
    }

    #[test]
    fn copy_entry_keeps_modification_times() {
        let d = tmp("mtime");
        fs::create_dir_all(d.join("src/deep")).unwrap();
        fs::write(d.join("src/deep/a"), "a").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::open(d.join("src/deep/a"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut perms = fs::metadata(d.join("src/deep/a")).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(d.join("src/deep/a"), perms).unwrap();

        copy_entry(&d.join("src"), &d.join("dst")).unwrap();
        let copied = fs::metadata(d.join("dst/deep/a")).unwrap();
        assert_eq!(copied.modified().unwrap(), old);
        assert!(copied.permissions().readonly());
        for f in ["src/deep/a", "dst/deep/a"] {
            let mut p = fs::metadata(d.join(f)).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            fs::set_permissions(d.join(f), p).unwrap();
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn input_globs() {
        let ws = tmp("globs");
        fs::create_dir_all(ws.join("src/deep")).unwrap();
        fs::write(ws.join("go.sum"), "a").unwrap();
        fs::write(ws.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(ws.join("src/deep/x.rs"), "x").unwrap();
        fs::write(ws.join("README.md"), "r").unwrap();

        let base = digest(&["**/*.rs", "go.sum"], &ws);
        fs::write(ws.join("README.md"), "changed").unwrap();
        assert_eq!(
            digest(&["**/*.rs", "go.sum"], &ws),
            base,
            "unmatched files don't count"
        );
        fs::write(ws.join("src/deep/x.rs"), "changed").unwrap();
        assert_ne!(
            digest(&["**/*.rs", "go.sum"], &ws),
            base,
            "** reaches nested files"
        );

        let dir = digest(&["src/"], &ws);
        fs::write(ws.join("src/deep/x.rs"), "again").unwrap();
        assert_ne!(
            digest(&["src/"], &ws),
            dir,
            "a directory pattern covers its files"
        );
        let star = digest(&["src/*.rs"], &ws);
        fs::write(ws.join("src/deep/x.rs"), "once more").unwrap();
        assert_eq!(digest(&["src/*.rs"], &ws), star, "* stays in one segment");
        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn relative_paths_stay_inside() {
        assert_eq!(relative("dist/").unwrap(), Path::new("dist"));
        assert!(relative("../x").is_err());
        assert!(relative("/etc").is_err());
        assert!(relative("").is_err());
        assert!(relative("./x").is_err());
    }

    #[test]
    fn copy_keeps_tree_and_modes() {
        let src = tmp("copy-src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::write(src.join("a/b/run.sh"), "#!/bin/sh").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(src.join("a/b/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dst = tmp("copy-dst");
        copy_entry(&src.join("a"), &dst.join("out/a")).unwrap();
        assert_eq!(walk(&dst).unwrap(), [Path::new("out/a/b/run.sh")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dst.join("out/a/b/run.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }
        fs::remove_dir_all(src).unwrap();
        fs::remove_dir_all(dst).unwrap();
    }
}
