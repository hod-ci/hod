//! Embeds cel-go's checker (celcheck/, compiled to WASI) in the crate. Set
//! KILN_CELCHECK_WASM to a prebuilt celcheck.wasm (a path relative to the
//! workspace root, or absolute) to build without Go.

// A build script: a panic is a failed build, with its message.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() {
    // Without the `check` feature there is no checker to embed.
    if env::var_os("CARGO_FEATURE_CHECK").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=KILN_CELCHECK_WASM");
    let wasm = match env::var_os("KILN_CELCHECK_WASM") {
        Some(path) => {
            // Relative paths are relative to the workspace root, not this crate.
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(path);
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(&path).unwrap_or_else(|e| panic!("KILN_CELCHECK_WASM={}: {e}", path.display()))
        }
        None => build_with_go(&out),
    };
    // Embedded uncompressed: binary size matters less than build and start time.
    fs::write(out.join("celcheck.wasm"), wasm).unwrap();
}

fn build_with_go(out: &Path) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../celcheck");
    let dir = dir
        .canonicalize()
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    println!("cargo:rerun-if-changed={}", dir.display());
    let target = out.join("celcheck.wasm");
    let status = Command::new("go")
        .args([
            "build",
            "-buildmode=c-shared",
            "-trimpath",
            "-ldflags=-s -w",
            "-o",
        ])
        .arg(&target)
        .arg(".")
        .current_dir(&dir)
        .env("GOOS", "wasip1")
        .env("GOARCH", "wasm")
        .env("GOFLAGS", "-mod=readonly")
        .status();
    match status {
        Ok(s) if s.success() => fs::read(&target).unwrap(),
        Ok(s) => panic!("building celcheck/ with Go failed ({s})"),
        Err(e) => panic!(
            "building the CEL checker needs Go 1.27+ on PATH ({e}); \
             or set KILN_CELCHECK_WASM to a prebuilt celcheck.wasm (`just celcheck`)"
        ),
    }
}
