//! A repository's files at a commit, as the compiler reads local
//! components from them (docs/design/components.md), and how symlinks in
//! them resolve: inside the repository only, the same way on the server,
//! in `kiln local run` and on a runner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a path in the repository is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A file without the executable bit.
    File,
    /// An executable file.
    Executable,
    /// A directory.
    Dir,
    /// A symbolic link; [`Files::link`] says where it points.
    Link,
}

/// The repository's files at the commit being compiled. Paths are relative
/// to the repository root, `/` separated, with no `.` or `..` segments.
/// Nothing follows symlinks: [`resolve`] does, inside the repository only.
pub trait Files {
    /// The file's contents, or `None` if there is no such file.
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String>;
    /// What `path` is, or `None` if it doesn't exist.
    fn kind(&self, path: &str) -> Option<FileKind>;
    /// Where the symlink at `path` points, as written.
    fn link(&self, path: &str) -> Option<String>;
    /// Every path under the directory `dir`, not following links.
    fn list(&self, dir: &str) -> Vec<String>;
}

/// No files: a pipeline compiled with these can't use local components.
pub struct NoFiles;

impl Files for NoFiles {
    fn read(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
    fn kind(&self, _: &str) -> Option<FileKind> {
        None
    }
    fn link(&self, _: &str) -> Option<String> {
        None
    }
    fn list(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
}

/// Files in memory, such as the blobs the server fetched for a commit.
#[derive(Debug, Clone, Default)]
pub struct MapFiles {
    /// Each file's contents, by path.
    pub files: BTreeMap<String, Vec<u8>>,
    /// What each path is: files, directories and links.
    pub kinds: BTreeMap<String, FileKind>,
    /// Each link's target, as written.
    pub links: BTreeMap<String, String>,
}

impl MapFiles {
    /// Adds a file, and its directories.
    pub fn insert(&mut self, path: &str, contents: impl Into<Vec<u8>>, executable: bool) {
        self.files.insert(path.to_string(), contents.into());
        let kind = if executable {
            FileKind::Executable
        } else {
            FileKind::File
        };
        self.add_kind(path, kind);
    }

    /// Adds a symlink to `target`, and its directories.
    pub fn insert_link(&mut self, path: &str, target: &str) {
        self.links.insert(path.to_string(), target.to_string());
        self.add_kind(path, FileKind::Link);
    }

    /// Records what `path` is, and that its parents are directories.
    pub fn add_kind(&mut self, path: &str, kind: FileKind) {
        self.kinds.insert(path.to_string(), kind);
        let mut dir = path;
        while let Some((parent, _)) = dir.rsplit_once('/') {
            self.kinds
                .entry(parent.to_string())
                .or_insert(FileKind::Dir);
            dir = parent;
        }
    }
}

impl Files for MapFiles {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.files.get(path).cloned())
    }
    fn kind(&self, path: &str) -> Option<FileKind> {
        self.kinds.get(path).copied()
    }
    fn link(&self, path: &str) -> Option<String> {
        self.links.get(path).cloned()
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        self.kinds
            .range(prefix.clone()..)
            .take_while(|(p, _)| p.starts_with(&prefix))
            .map(|(p, _)| p.clone())
            .collect()
    }
}

/// Published components' files, for the compiler: each under its
/// manifest digest's hex ([`Published::dir`]), as fetched from a registry
/// or the server (docs/design/components.md, section 8).
#[derive(Debug, Clone, Default)]
pub struct Published {
    /// The files, under each component's directory.
    pub files: MapFiles,
}

impl Published {
    /// The directory a component's files are under: its digest's hex.
    pub fn dir(digest: &str) -> String {
        digest.strip_prefix("sha256:").unwrap_or(digest).to_owned()
    }

    /// Whether the component with this digest is here.
    pub fn has(&self, digest: &str) -> bool {
        self.files.kind(&Published::dir(digest)) == Some(FileKind::Dir)
    }

    /// The `component.yaml` of the component with this digest, if it's
    /// here: for the components a published template's steps use.
    pub fn manifest(&self, digest: &str) -> Option<String> {
        let bytes = self
            .files
            .read(&format!("{}/component.yaml", Published::dir(digest)))
            .ok()??;
        String::from_utf8(bytes).ok()
    }

    /// Adds the component unpacked at `path`.
    pub fn insert_dir(&mut self, digest: &str, path: &std::path::Path) -> std::io::Result<()> {
        fn walk(files: &mut MapFiles, at: &std::path::Path, rel: &str) -> std::io::Result<()> {
            let mut entries: Vec<_> = std::fs::read_dir(at)?.collect::<Result<_, _>>()?;
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for e in entries {
                let name = format!("{rel}/{}", e.file_name().to_string_lossy());
                let ft = e.file_type()?;
                if ft.is_symlink() {
                    let target = std::fs::read_link(e.path())?;
                    files.insert_link(&name, &target.to_string_lossy());
                } else if ft.is_dir() {
                    files.add_kind(&name, FileKind::Dir);
                    walk(files, &e.path(), &name)?;
                } else {
                    files.insert(&name, std::fs::read(e.path())?, executable(&e.metadata()?));
                }
            }
            Ok(())
        }
        let dir = Published::dir(digest);
        self.files.add_kind(&dir, FileKind::Dir);
        walk(&mut self.files, path, &dir)
    }
}

#[cfg(unix)]
fn executable(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_m: &std::fs::Metadata) -> bool {
    false
}

/// The files under a directory, such as a working tree.
pub struct FsFiles {
    root: PathBuf,
}

impl FsFiles {
    /// The files under `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        FsFiles { root: root.into() }
    }

    fn path(&self, path: &str) -> Option<PathBuf> {
        let safe = !path.is_empty()
            && !path.starts_with('/')
            && path
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..");
        safe.then(|| self.root.join(Path::new(path)))
    }

    fn walk(&self, dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = format!("{rel}/{name}");
            out.push(path.clone());
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                self.walk(&e.path(), &path, out);
            }
        }
    }
}

impl Files for FsFiles {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(p) = self.path(path) else {
            return Ok(None);
        };
        // A link isn't read through: [`resolve`] says where it points.
        if p.symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Ok(None);
        }
        match std::fs::read(&p) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{path}: {e}")),
        }
    }

    fn kind(&self, path: &str) -> Option<FileKind> {
        let meta = std::fs::symlink_metadata(self.path(path)?).ok()?;
        if meta.file_type().is_symlink() {
            return Some(FileKind::Link);
        }
        if meta.is_dir() {
            return Some(FileKind::Dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                return Some(FileKind::Executable);
            }
        }
        Some(FileKind::File)
    }

    fn link(&self, path: &str) -> Option<String> {
        let target = std::fs::read_link(self.path(path)?).ok()?;
        Some(target.to_string_lossy().into_owned())
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = self.path(dir) {
            self.walk(&p, dir, &mut out);
        }
        out
    }
}

/// Most links one path may go through.
const MAX_LINKS: usize = 40;

/// Where the link at `link` points, as a repository path: its `target`
/// taken from the link's directory. `None` if it leaves the repository:
/// an absolute target, or `..` past the root.
pub fn link_target(link: &str, target: &str) -> Option<String> {
    if target.starts_with('/') || target.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = link.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `path` with every symlink on the way followed, inside the repository
/// only, and what it is. `Ok(None)` if it doesn't exist (a dangling link
/// included); an error for a link that leaves the repository, or too many
/// links.
pub fn resolve(files: &dyn Files, path: &str) -> Result<Option<(String, FileKind)>, String> {
    let mut path = path.to_string();
    let mut hops = 0;
    'again: loop {
        let segs: Vec<&str> = path.split('/').collect();
        for i in 1..=segs.len() {
            let prefix = segs[..i].join("/");
            match files.kind(&prefix) {
                None => return Ok(None),
                Some(FileKind::Link) => {
                    hops += 1;
                    if hops > MAX_LINKS {
                        return Err(format!("{path}: too many symlinks"));
                    }
                    let target = files.link(&prefix).unwrap_or_default();
                    let Some(to) = link_target(&prefix, &target) else {
                        return Err(format!(
                            "{prefix} -> {target}: a link in a component must point inside the repository"
                        ));
                    };
                    let rest = &segs[i..];
                    path = if rest.is_empty() {
                        to
                    } else {
                        format!("{to}/{}", rest.join("/"))
                    };
                    continue 'again;
                }
                Some(kind) if i == segs.len() => return Ok(Some((path, kind))),
                Some(FileKind::Dir) => {}
                // A file in the middle of a path: nothing under it.
                Some(_) => return Ok(None),
            }
        }
        return Ok(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_resolve_inside_the_repository_only() {
        let mut f = MapFiles::default();
        f.insert("scripts/common.sh", "x", true);
        f.insert_link("c/run", "bin/tool");
        f.insert("c/bin/tool", "x", true);
        f.insert_link("c/common", "../scripts/common.sh");
        f.insert_link("c/lib", "../scripts");
        f.insert_link("c/out", "../../etc/passwd");
        f.insert_link("c/abs", "/etc/passwd");
        f.insert_link("c/gone", "nothing");
        f.insert_link("alias", "c");
        let ok = |p: &str| resolve(&f, p).unwrap();
        assert_eq!(
            ok("c/run"),
            Some(("c/bin/tool".into(), FileKind::Executable))
        );
        assert_eq!(
            ok("c/common"),
            Some(("scripts/common.sh".into(), FileKind::Executable))
        );
        assert_eq!(
            ok("c/lib/common.sh"),
            Some(("scripts/common.sh".into(), FileKind::Executable))
        );
        assert_eq!(
            ok("alias/run"),
            Some(("c/bin/tool".into(), FileKind::Executable))
        );
        assert_eq!(ok("c/gone"), None);
        assert!(
            resolve(&f, "c/out")
                .unwrap_err()
                .contains("inside the repository")
        );
        assert!(
            resolve(&f, "c/abs")
                .unwrap_err()
                .contains("inside the repository")
        );
        f.insert_link("loop", "loop");
        assert!(
            resolve(&f, "loop")
                .unwrap_err()
                .contains("too many symlinks")
        );
        assert_eq!(f.list("c").len(), 8);
    }
}
