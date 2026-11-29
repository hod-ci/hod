//! With the `ui` feature, embeds the web UI's build (ui/dist): writes
//! `$OUT_DIR/ui_assets.rs`, a list of every file's path and bytes, which
//! src/ui.rs includes. `just ui-build` makes ui/dist.

use std::path::{Path, PathBuf};

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let target = out.join("ui_assets.rs");
    // Without this, Cargo reruns the script after any change in the package.
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_UI").is_none() {
        std::fs::write(&target, "pub static ASSETS: &[(&str, &[u8])] = &[];\n")
            .expect("writing ui_assets.rs");
        return;
    }
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/dist");
    println!("cargo::rerun-if-changed={}", dist.display());
    assert!(
        dist.join("index.html").is_file(),
        "the `ui` feature embeds ui/dist, which isn't built: run `just ui-build` first"
    );
    let mut files = Vec::new();
    walk(&dist, &dist, &mut files);
    files.sort();
    let mut code = String::from("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in files {
        println!("cargo::rerun-if-changed={}", abs.display());
        code.push_str(&format!(
            "    ({rel:?}, include_bytes!({:?})),\n",
            abs.display().to_string()
        ));
    }
    code.push_str("];\n");
    std::fs::write(&target, code).expect("writing ui_assets.rs");
}

/// Every file under `dir`, as (path from `root` with `/`, absolute path).
/// Source maps stay out of the binary.
fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    for e in std::fs::read_dir(dir).expect("reading ui/dist") {
        let path = e.expect("reading ui/dist").path();
        if path.is_dir() {
            walk(root, &path, files);
        } else if !is_source_map(&path) {
            let rel = path.strip_prefix(root).expect("under ui/dist");
            let rel = rel.to_string_lossy().replace('\\', "/");
            let abs = path.canonicalize().expect("canonical path");
            files.push((rel, abs));
        }
    }
}

/// A source map, or a compressed copy of one, by its file name only: a
/// `.map` elsewhere in the path (a worktree named `kiln.mapping`) says
/// nothing.
fn is_source_map(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    [".map", ".map.br", ".map.gz"]
        .iter()
        .any(|ext| name.ends_with(ext))
}
