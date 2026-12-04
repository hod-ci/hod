//! The component artifact (design/components.md, section 8): one OCI
//! manifest whose config is `component.yaml` and whose one layer is a
//! gzipped tar of the component's files.
//!
//! The tar is the same for the same files: sorted paths, mtime 0, owner 0,
//! modes 0644 or 0755, links kept. Unpacking refuses anything that could land
//! outside its directory, since the bytes come from a registry.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// `artifactType` of a component's manifest.
pub const ARTIFACT_TYPE: &str = "application/vnd.hod.component.v1";
/// Media type of the config blob, `component.yaml`.
pub const CONFIG_TYPE: &str = "application/vnd.hod.component.config.v1+yaml";
/// Media type of the files layer.
pub const FILES_TYPE: &str = "application/vnd.hod.component.files.v1.tar+gzip";
/// Media type of an OCI image manifest.
pub const MANIFEST_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// The largest files layer, packed.
pub const MAX_FILES: u64 = 64 << 20;
/// The largest unpacked total.
pub const MAX_UNPACKED: u64 = 256 << 20;
/// The largest `component.yaml`.
pub const MAX_CONFIG: u64 = 1 << 20;
/// The most entries in the files layer.
pub const MAX_ENTRIES: usize = 10_000;

/// A component's two blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// `component.yaml`.
    pub config: Vec<u8>,
    /// The gzipped tar of the component's directory, `component.yaml` included.
    pub files: Vec<u8>,
}

/// An OCI content descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    /// What the content is.
    pub media_type: String,
    /// `sha256:<hex>` of the content.
    pub digest: String,
    /// Its length in bytes.
    pub size: u64,
    /// The type of artifact it is, for manifests in an index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
    /// Annotations.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub annotations: std::collections::BTreeMap<String, String>,
}

impl Descriptor {
    /// Describes `bytes` as `media_type`.
    pub fn of(media_type: &str, bytes: &[u8]) -> Descriptor {
        Descriptor {
            media_type: media_type.to_owned(),
            digest: digest(bytes),
            size: bytes.len() as u64,
            artifact_type: None,
            annotations: Default::default(),
        }
    }
}

/// An OCI image manifest, the fields Hod writes and reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Always 2.
    pub schema_version: u32,
    /// [`MANIFEST_TYPE`].
    pub media_type: String,
    /// [`ARTIFACT_TYPE`] for a component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
    /// The config blob.
    pub config: Descriptor,
    /// The layers.
    pub layers: Vec<Descriptor>,
    /// The manifest this one refers to (a signature's component).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Descriptor>,
    /// Annotations.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub annotations: std::collections::BTreeMap<String, String>,
}

/// `sha256:<hex>` of `bytes`.
pub fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

impl Artifact {
    /// The manifest for this artifact, serialized, and its digest. No
    /// annotations: the bytes depend only on the two blobs, so publishing the
    /// same files gives the same digest.
    pub fn manifest(&self) -> (Vec<u8>, String) {
        let m = Manifest {
            schema_version: 2,
            media_type: MANIFEST_TYPE.to_owned(),
            artifact_type: Some(ARTIFACT_TYPE.to_owned()),
            config: Descriptor::of(CONFIG_TYPE, &self.config),
            layers: vec![Descriptor::of(FILES_TYPE, &self.files)],
            subject: None,
            annotations: Default::default(),
        };
        // Serializing a struct of strings and numbers can't fail.
        let bytes = serde_json::to_vec(&m).unwrap_or_default();
        let d = digest(&bytes);
        (bytes, d)
    }

    /// Checks that `manifest` is a component manifest, and returns the
    /// config and files descriptors after checking their sizes.
    pub fn descriptors(manifest: &[u8]) -> Result<(Descriptor, Descriptor), ArtifactError> {
        let m: Manifest = serde_json::from_slice(manifest).map_err(ArtifactError::Manifest)?;
        if m.artifact_type.as_deref() != Some(ARTIFACT_TYPE) || m.config.media_type != CONFIG_TYPE {
            return Err(ArtifactError::NotComponent);
        }
        let [files] =
            <[Descriptor; 1]>::try_from(m.layers).map_err(|_| ArtifactError::NotComponent)?;
        if files.media_type != FILES_TYPE {
            return Err(ArtifactError::NotComponent);
        }
        if m.config.size > MAX_CONFIG || files.size > MAX_FILES {
            return Err(ArtifactError::TooLarge);
        }
        Ok((m.config, files))
    }

    /// Packs the component in `dir`. `config` is the `component.yaml` to
    /// publish, which may differ from the one on disk (an image pinned to its
    /// digest); it replaces the file in the tar too.
    pub fn pack(dir: &Path, config: Vec<u8>) -> Result<Artifact, ArtifactError> {
        let mut paths = Vec::new();
        walk(dir, Path::new(""), &mut paths)?;
        paths.sort();
        if paths.len() > MAX_ENTRIES {
            return Err(ArtifactError::TooLarge);
        }
        let gz = GzEncoder::new(Vec::new(), Compression::best());
        let mut tar = tar::Builder::new(gz);
        for rel in &paths {
            let full = dir.join(rel);
            let meta =
                fs::symlink_metadata(&full).map_err(|e| ArtifactError::Read(full.clone(), e))?;
            let mut h = tar::Header::new_ustar();
            h.set_mtime(0);
            h.set_uid(0);
            h.set_gid(0);
            let name = slash(rel);
            let ft = meta.file_type();
            let add = if ft.is_dir() {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_mode(0o755);
                h.set_size(0);
                tar.append_data(&mut h, format!("{name}/"), io::empty())
            } else if ft.is_symlink() {
                let target =
                    fs::read_link(&full).map_err(|e| ArtifactError::Read(full.clone(), e))?;
                if !inside(rel, &target) {
                    return Err(ArtifactError::Link(rel.clone(), target));
                }
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_mode(0o777);
                h.set_size(0);
                tar.append_link(&mut h, &name, &target)
            } else {
                let data = if name == "component.yaml" {
                    config.clone()
                } else {
                    fs::read(&full).map_err(|e| ArtifactError::Read(full.clone(), e))?
                };
                h.set_entry_type(tar::EntryType::Regular);
                h.set_mode(if executable(&meta) { 0o755 } else { 0o644 });
                h.set_size(data.len() as u64);
                tar.append_data(&mut h, &name, data.as_slice())
            };
            add.map_err(ArtifactError::Pack)?;
        }
        let files = tar
            .into_inner()
            .and_then(|gz| gz.finish())
            .map_err(ArtifactError::Pack)?;
        if files.len() as u64 > MAX_FILES || config.len() as u64 > MAX_CONFIG {
            return Err(ArtifactError::TooLarge);
        }
        Ok(Artifact { config, files })
    }

    /// Unpacks the files layer into `dir`, which must not exist yet.
    /// Refuses absolute paths, `..`, links leaving the component, hard links,
    /// devices and FIFOs, and more than the size and entry limits.
    pub fn unpack(&self, dir: &Path) -> Result<(), ArtifactError> {
        use tar::EntryType;
        fs::create_dir_all(dir).map_err(|e| ArtifactError::Write(dir.to_owned(), e))?;
        let limited = GzDecoder::new(self.files.as_slice()).take(MAX_UNPACKED + 1);
        let mut tar = tar::Archive::new(limited);
        tar.set_preserve_permissions(false);
        tar.set_unpack_xattrs(false);
        let mut count = 0usize;
        let mut total = 0u64;
        let mut links = Vec::new();
        for entry in tar.entries().map_err(ArtifactError::Unpack)? {
            let mut entry = entry.map_err(ArtifactError::Unpack)?;
            count += 1;
            total += entry.header().size().unwrap_or(0);
            if count > MAX_ENTRIES || total > MAX_UNPACKED {
                return Err(ArtifactError::TooLarge);
            }
            let path = entry.path().map_err(ArtifactError::Unpack)?.into_owned();
            if !plain(&path) {
                return Err(ArtifactError::Entry(path));
            }
            let to = dir.join(&path);
            match entry.header().entry_type() {
                EntryType::Directory => {
                    refuse_through_link(dir, &path)?;
                    if is_link(&to) {
                        return Err(ArtifactError::Entry(path));
                    }
                    fs::create_dir_all(&to).map_err(|e| ArtifactError::Write(to.clone(), e))?;
                }
                EntryType::Regular | EntryType::Continuous => {
                    let mode = entry.header().mode().unwrap_or(0o644);
                    // Before making its directories: through a link they
                    // could be made outside `dir`.
                    refuse_through_link(dir, &path)?;
                    if let Some(parent) = to.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| ArtifactError::Write(to.clone(), e))?;
                    }
                    // create_new: never write through a link an earlier
                    // entry put here.
                    let mut out = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&to)
                        .map_err(|e| ArtifactError::Write(to.clone(), e))?;
                    io::copy(&mut entry, &mut out)
                        .map_err(|e| ArtifactError::Write(to.clone(), e))?;
                    out.flush()
                        .map_err(|e| ArtifactError::Write(to.clone(), e))?;
                    set_mode(&to, if mode & 0o111 != 0 { 0o755 } else { 0o644 })?;
                }
                EntryType::Symlink => {
                    let target = entry
                        .link_name()
                        .map_err(ArtifactError::Unpack)?
                        .unwrap_or_default()
                        .into_owned();
                    if !inside(&path, &target) {
                        return Err(ArtifactError::Link(path, target));
                    }
                    refuse_through_link(dir, &path)?;
                    if let Some(parent) = to.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| ArtifactError::Write(to.clone(), e))?;
                    }
                    symlink(&target, &to)?;
                    links.push((path, target));
                }
                _ => return Err(ArtifactError::Entry(path)),
            }
        }
        // `inside` reads a target lexically; a `..` after another link
        // (`a/l -> ..`, `out -> a/l/../..`) would leave the component, so a
        // target may not go through a link, whatever order they came in.
        for (path, target) in links {
            if through_link(dir, &path, &target) {
                return Err(ArtifactError::Link(path, target));
            }
        }
        Ok(())
    }
}

/// A parent of `path` that is a link would let a later entry write outside
/// `dir`; links point inside the component, but refusing is simpler than
/// resolving.
fn refuse_through_link(dir: &Path, path: &Path) -> Result<(), ArtifactError> {
    let mut at = dir.to_owned();
    let parts: Vec<_> = path.components().collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        at.push(part);
        if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(ArtifactError::Entry(path.to_owned()));
        }
    }
    Ok(())
}

fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// Whether the link at `at` (relative to `dir`) reaches `target` through
/// another link.
fn through_link(dir: &Path, at: &Path, target: &Path) -> bool {
    let mut cur = at.parent().map(Path::to_path_buf).unwrap_or_default();
    let parts: Vec<_> = target.components().collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        match part {
            Component::Normal(n) => {
                cur.push(n);
                if is_link(&dir.join(&cur)) {
                    return true;
                }
            }
            Component::ParentDir => {
                cur.pop();
            }
            _ => {}
        }
    }
    false
}

#[cfg(unix)]
fn symlink(target: &Path, at: &Path) -> Result<(), ArtifactError> {
    std::os::unix::fs::symlink(target, at).map_err(|e| ArtifactError::Write(at.to_owned(), e))
}

#[cfg(not(unix))]
fn symlink(_target: &Path, at: &Path) -> Result<(), ArtifactError> {
    Err(ArtifactError::Entry(at.to_owned()))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), ArtifactError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| ArtifactError::Write(path.to_owned(), e))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), ArtifactError> {
    Ok(())
}

#[cfg(unix)]
fn executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_meta: &fs::Metadata) -> bool {
    false
}

/// The paths under `dir`, relative, directories included. Anything that
/// isn't a file, a directory or a link is refused.
fn walk(dir: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), ArtifactError> {
    let here = dir.join(rel);
    let entries = fs::read_dir(&here).map_err(|e| ArtifactError::Read(here.clone(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| ArtifactError::Read(here.clone(), e))?;
        let path = rel.join(entry.file_name());
        let ft = entry
            .file_type()
            .map_err(|e| ArtifactError::Read(dir.join(&path), e))?;
        if ft.is_dir() {
            out.push(path.clone());
            walk(dir, &path, out)?;
        } else if ft.is_file() || ft.is_symlink() {
            out.push(path);
        } else {
            return Err(ArtifactError::Entry(path));
        }
        if out.len() > MAX_ENTRIES {
            return Err(ArtifactError::TooLarge);
        }
    }
    Ok(())
}

/// A relative path with no `..`.
fn plain(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Whether a link at `at` (relative) to `target` stays inside the component.
fn inside(at: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    // How deep the link's directory is; a `..` past the top leaves.
    let mut depth = at.components().count().saturating_sub(1);
    for c in target.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

fn slash(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// A component that can't be packed or unpacked.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ArtifactError {
    /// Reading the component's files.
    #[error("reading {}", .0.display())]
    Read(PathBuf, #[source] io::Error),
    /// Writing an unpacked file.
    #[error("writing {}", .0.display())]
    Write(PathBuf, #[source] io::Error),
    /// Building the tar.
    #[error("packing the component's files")]
    Pack(#[source] io::Error),
    /// Reading the tar.
    #[error("unpacking the component's files")]
    Unpack(#[source] io::Error),
    /// A link leaving the component.
    #[error("{} links to {}, outside the component", .0.display(), .1.display())]
    Link(PathBuf, PathBuf),
    /// An entry that could land outside, or isn't a file, directory or link.
    #[error("{} isn't a file, a directory or a link inside the component", .0.display())]
    Entry(PathBuf),
    /// Over a size or count limit.
    #[error("the component is larger than {} MiB packed, {} MiB unpacked or {MAX_ENTRIES} files", MAX_FILES >> 20, MAX_UNPACKED >> 20)]
    TooLarge,
    /// The manifest isn't JSON.
    #[error("reading the manifest")]
    Manifest(#[source] serde_json::Error),
    /// Another kind of artifact.
    #[error(
        "not a Hod component (artifactType {ARTIFACT_TYPE}, a component.yaml config and one files layer)"
    )]
    NotComponent,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hod-oci-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn component(dir: &Path) {
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("component.yaml"), "name: x\n").unwrap();
        fs::write(dir.join("lib/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        set_mode(&dir.join("lib/run.sh"), 0o700).unwrap();
        std::os::unix::fs::symlink("lib/run.sh", dir.join("run")).unwrap();
    }

    #[test]
    fn packing_is_deterministic_and_round_trips() {
        let base = tmp("pack");
        let (a, b) = (base.join("a"), base.join("b"));
        component(&a);
        component(&b);
        // Different mtimes and modes beyond the executable bit don't matter.
        set_mode(&b.join("lib/run.sh"), 0o755).unwrap();
        let pa = Artifact::pack(&a, b"name: x\n".to_vec()).unwrap();
        let pb = Artifact::pack(&b, b"name: x\n".to_vec()).unwrap();
        assert_eq!(pa, pb);
        assert_eq!(pa.manifest().1, pb.manifest().1);

        let out = base.join("out");
        pa.unpack(&out).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("run")).unwrap(),
            "#!/bin/sh\necho hi\n"
        );
        assert!(executable(&fs::metadata(out.join("lib/run.sh")).unwrap()));
        let (config, files) = Artifact::descriptors(&pa.manifest().0).unwrap();
        assert_eq!(config.digest, digest(b"name: x\n"));
        assert_eq!(files.digest, digest(&pa.files));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn the_published_config_replaces_the_file() {
        let base = tmp("config");
        component(&base.join("c"));
        let a = Artifact::pack(&base.join("c"), b"name: pinned\n".to_vec()).unwrap();
        a.unpack(&base.join("out")).unwrap();
        assert_eq!(
            fs::read_to_string(base.join("out/component.yaml")).unwrap(),
            "name: pinned\n"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn links_must_stay_inside() {
        let base = tmp("links");
        let c = base.join("c");
        component(&c);
        std::os::unix::fs::symlink("../../etc/passwd", c.join("lib/evil")).unwrap();
        assert!(matches!(
            Artifact::pack(&c, vec![]),
            Err(ArtifactError::Link(..))
        ));
        assert!(inside(Path::new("a/b"), Path::new("../c")));
        assert!(!inside(Path::new("a"), Path::new("../c")));
        assert!(!inside(Path::new("a"), Path::new("/etc")));
        let _ = fs::remove_dir_all(base);
    }

    /// A gzipped tar with one raw entry, past the tar crate's own checks.
    fn hostile(name: &str, kind: tar::EntryType, link: &str) -> Artifact {
        let mut h = tar::Header::new_gnu();
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_entry_type(kind);
        let data: &[u8] = if kind == tar::EntryType::Regular {
            b"evil"
        } else {
            b""
        };
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        tar.append(&h, data).unwrap();
        Artifact {
            config: vec![],
            files: tar.into_inner().unwrap().finish().unwrap(),
        }
    }

    #[test]
    fn unpacking_refuses_escapes() {
        use tar::EntryType::{Block, Fifo, Link, Regular, Symlink};
        let base = tmp("evil");
        for (i, (name, kind, link)) in [
            ("../escape", Regular, ""),
            ("a/../../escape", Regular, ""),
            ("/tmp/hod-oci-escape", Regular, ""),
            ("hard", Link, "x"),
            ("out", Symlink, "../outside"),
            ("abs", Symlink, "/etc"),
            ("dev", Block, ""),
            ("pipe", Fifo, ""),
        ]
        .into_iter()
        .enumerate()
        {
            let e = hostile(name, kind, link).unpack(&base.join(i.to_string()));
            assert!(e.is_err(), "{name}");
        }
        assert!(!base.join("escape").exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn unpacking_refuses_link_chains() {
        let entry = |name: &str, kind: tar::EntryType, link: &str| {
            let mut h = tar::Header::new_gnu();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
            h.set_entry_type(kind);
            h.set_mode(0o644);
            h.set_size(if kind == tar::EntryType::Regular {
                1
            } else {
                0
            });
            h.set_cksum();
            h
        };
        let pack = |entries: &[(&str, tar::EntryType, &str)]| {
            let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            for (name, kind, link) in entries {
                let h = entry(name, *kind, link);
                let data: &[u8] = if *kind == tar::EntryType::Regular {
                    b"x"
                } else {
                    b""
                };
                tar.append(&h, data).unwrap();
            }
            Artifact {
                config: Vec::new(),
                files: tar.into_inner().unwrap().finish().unwrap(),
            }
        };
        use tar::EntryType::{Directory, Regular, Symlink};
        let base = tmp("chain");
        // A link through a link, and a file written through a link.
        for (i, entries) in [
            vec![
                ("a/", Directory, ""),
                ("a/l", Symlink, ".."),
                ("out", Symlink, "a/l/../x"),
            ],
            vec![
                ("out", Symlink, "a/l/../x"),
                ("a/", Directory, ""),
                ("a/l", Symlink, ".."),
            ],
            vec![("f", Symlink, "g"), ("f", Regular, "")],
            vec![("d", Symlink, "e"), ("d/", Directory, "")],
            // `b` leads to the unpack directory's parent; a file or link
            // under it is refused before its directories are made there.
            vec![
                ("a/", Directory, ""),
                ("a/l", Symlink, ".."),
                ("b", Symlink, "a/l/.."),
                ("b/made/f", Regular, ""),
            ],
            vec![
                ("a/", Directory, ""),
                ("a/l", Symlink, ".."),
                ("b", Symlink, "a/l/.."),
                ("b/made-by-link/s", Symlink, "t"),
            ],
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                pack(&entries).unpack(&base.join(i.to_string())).is_err(),
                "{i}"
            );
        }
        assert!(!base.join("g").exists() && !base.join("x").exists());
        assert!(!base.join("made").exists() && !base.join("made-by-link").exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn foreign_manifests_are_refused() {
        let m = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:00","size":2},"layers":[]}"#;
        assert!(matches!(
            Artifact::descriptors(m),
            Err(ArtifactError::NotComponent)
        ));
    }
}
