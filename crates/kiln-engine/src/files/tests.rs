use super::*;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kiln-files-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn digest(inputs: &[&str], ws: &Path) -> Vec<u8> {
    let inputs = Inputs::new(&inputs.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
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
