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

/// Unpacks a gzipped tar at `from` into `dir`. Entries can't escape `dir`.
pub(crate) fn unpack(from: &Path, dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut tar = tar::Archive::new(GzDecoder::new(io::BufReader::new(File::open(from)?)));
    tar.set_preserve_permissions(true);
    tar.unpack(dir)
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
}
