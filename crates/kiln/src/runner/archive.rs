//! Job output archives: a staged outputs directory as a gzipped tar, written
//! to a file while its SHA-256 is computed, and unpacked again for the jobs
//! that need it. Blocking; the supervisor runs these in `spawn_blocking`.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

/// Size and SHA-256 (hex) of a written archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Packed {
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// A writer that hashes and counts what passes through.
struct Hashing<W> {
    inner: W,
    hash: Sha256,
    size: u64,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Packs the contents of `dir` into a gzipped tar at `to`. Symlinks are
/// stored as links, not followed.
pub(crate) fn pack(dir: &Path, to: &Path) -> io::Result<Packed> {
    let out = Hashing {
        inner: BufWriter::new(File::create(to)?),
        hash: Sha256::new(),
        size: 0,
    };
    let mut tar = tar::Builder::new(GzEncoder::new(out, Compression::fast()));
    tar.follow_symlinks(false);
    tar.append_dir_all(".", dir)?;
    let mut out = tar.into_inner()?.finish()?;
    out.flush()?;
    Ok(Packed {
        size: out.size,
        sha256: hex::encode(out.hash.finalize()),
    })
}

/// Unpacks a gzipped tar at `from` into `dir`. Archives come from other
/// jobs (outputs) and other runs (cache entries), so anything that could
/// land outside `dir` is refused, not skipped: absolute paths, `..`, hard
/// links leaving the archive, devices and FIFOs. `unpack_in` also refuses
/// to write through a symlink that leads out of `dir`.
pub(crate) fn unpack(from: &Path, dir: &Path) -> io::Result<()> {
    use tar::EntryType;
    std::fs::create_dir_all(dir)?;
    let mut tar = tar::Archive::new(GzDecoder::new(io::BufReader::new(File::open(from)?)));
    tar.set_preserve_permissions(true);
    let bad = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    // Directories last, as tar's own unpack does, so a read-only directory
    // doesn't stop what goes in it.
    let mut dirs = Vec::new();
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !plain(&path) {
            return Err(bad(format!(
                "archive entry {} leaves the directory",
                path.display()
            )));
        }
        match entry.header().entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::Symlink => {}
            EntryType::Directory => {
                dirs.push(entry);
                continue;
            }
            EntryType::Link => {
                let target = entry.link_name()?.unwrap_or_default().into_owned();
                if !plain(&target) {
                    return Err(bad(format!(
                        "archive entry {} links to {}",
                        path.display(),
                        target.display()
                    )));
                }
            }
            other => {
                return Err(bad(format!(
                    "archive entry {} is a {other:?}",
                    path.display()
                )));
            }
        }
        if !entry.unpack_in(dir)? {
            return Err(bad(format!("archive entry {} was refused", path.display())));
        }
    }
    for mut d in dirs.into_iter().rev() {
        d.unpack_in(dir)?;
    }
    Ok(())
}

/// A relative path with no `..`.
fn plain(path: &Path) -> bool {
    use std::path::Component;
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let base = std::env::temp_dir().join(format!("kiln-archive-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("out/sub")).unwrap();
        std::fs::write(src.join("out/a.txt"), "a").unwrap();
        std::fs::write(src.join("out/sub/b.txt"), "b").unwrap();
        let file = base.join("x.tar.gz");
        let packed = pack(&src, &file).unwrap();
        assert_eq!(packed.size, std::fs::metadata(&file).unwrap().len());
        let digest = hex::encode(Sha256::digest(std::fs::read(&file).unwrap()));
        assert_eq!(packed.sha256, digest);
        let dst = base.join("dst");
        unpack(&file, &dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join("out/sub/b.txt")).unwrap(),
            "b"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    /// A gzipped tar with one entry, its name written raw so the tar crate's
    /// own checks don't stop it.
    fn hostile(file: &Path, name: &str, kind: tar::EntryType, link: &str) {
        let mut h = tar::Header::new_gnu();
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_entry_type(kind);
        h.set_size(if kind == tar::EntryType::Regular {
            4
        } else {
            0
        });
        h.set_mode(0o644);
        h.set_cksum();
        let mut tar = tar::Builder::new(GzEncoder::new(
            File::create(file).unwrap(),
            Compression::fast(),
        ));
        let data: &[u8] = if kind == tar::EntryType::Regular {
            b"evil"
        } else {
            b""
        };
        tar.append(&h, data).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn archives_cant_write_outside_their_directory() {
        use tar::EntryType::{Block, Fifo, Link, Regular, Symlink};
        let base = std::env::temp_dir().join(format!("kiln-archive-evil-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("x.tar.gz");
        let dst = base.join("dst");
        for (name, kind, link) in [
            ("../escape", Regular, ""),
            ("a/../../escape", Regular, ""),
            ("/tmp/kiln-escape", Regular, ""),
            ("passwd", Link, "/etc/passwd"),
            ("up", Link, "../outside"),
            ("dev", Block, ""),
            ("pipe", Fifo, ""),
        ] {
            hostile(&file, name, kind, link);
            let e = unpack(&file, &dst).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{name}: {e}");
        }
        assert!(!base.join("escape").exists());

        // A symlink out of the directory, then a file written through it.
        let mut tar = tar::Builder::new(GzEncoder::new(
            File::create(&file).unwrap(),
            Compression::fast(),
        ));
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(Symlink);
        h.set_size(0);
        tar.append_link(&mut h, "out", &base).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o644);
        tar.append_data(&mut h, "out/through", &b"evil"[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        assert!(unpack(&file, &base.join("dst2")).is_err());
        assert!(!base.join("through").exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
