use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// A root `<d>/root` and a secret outside it, `<d>/secret`.
fn tmp(name: &str) -> (PathBuf, PathBuf) {
    let d = std::env::temp_dir().join(format!("kiln-beneath-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("root")).unwrap();
    fs::write(d.join("secret"), "host secret").unwrap();
    (d.join("root"), d)
}

fn read(root: &Path, path: &Path) -> io::Result<String> {
    let mut s = String::new();
    io::Read::read_to_string(&mut open(root, path)?, &mut s)?;
    Ok(s)
}

#[test]
fn reads_refuse_links_that_leave_the_root() {
    let (root, d) = tmp("read");
    symlink(d.join("secret"), root.join("abs")).unwrap();
    symlink("../secret", root.join("rel")).unwrap();
    symlink("/", root.join("top")).unwrap();
    for p in ["abs", "rel", "top/etc/hostname"] {
        let e = read(&root, &root.join(p)).unwrap_err();
        assert!(
            is_escape(&e) || e.to_string().contains("outside the job's directory"),
            "{p}: {e}"
        );
        assert!(e.to_string().contains(p), "{e}");
    }
    let e = symlink_metadata(&root, &root.join("top/etc")).unwrap_err();
    assert!(e.to_string().contains("outside"), "{e}");
}

#[test]
fn links_inside_the_root_are_followed() {
    let (root, _d) = tmp("inside");
    fs::create_dir_all(root.join("target/out")).unwrap();
    fs::write(root.join("target/out/a"), "a").unwrap();
    symlink("target", root.join("build")).unwrap();
    symlink("build/out/a", root.join("v")).unwrap();
    assert_eq!(read(&root, &root.join("build/out/a")).unwrap(), "a");
    assert_eq!(read(&root, &root.join("v")).unwrap(), "a");
}

#[test]
fn copy_out_keeps_links_as_links_and_refuses_escaping_parents() {
    let (root, d) = tmp("out");
    fs::create_dir_all(root.join("dist/sub")).unwrap();
    fs::write(root.join("dist/sub/f"), "f").unwrap();
    symlink(d.join("secret"), root.join("dist/leak")).unwrap();
    symlink("/", root.join("x")).unwrap();
    let stage = d.join("stage");
    copy_out(&root, &root.join("dist"), &stage.join("dist")).unwrap();
    assert_eq!(fs::read_to_string(stage.join("dist/sub/f")).unwrap(), "f");
    // The link comes out as a link, not as the secret's contents.
    assert!(
        stage
            .join("dist/leak")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(stage.join("dist/leak")).unwrap(),
        d.join("secret")
    );
    let e = copy_out(&root, &root.join("x/etc"), &stage.join("x/etc")).unwrap_err();
    assert!(e.to_string().contains("outside"), "{e}");
    assert!(!stage.join("x/etc").exists());
}

#[test]
fn copy_in_never_writes_through_a_link_that_leaves_the_root() {
    let (root, d) = tmp("in");
    let outside = d.join("outside");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, root.join("evil")).unwrap();
    symlink(d.join("secret"), root.join("file")).unwrap();
    let src = d.join("src");
    fs::create_dir_all(src.join("evil")).unwrap();
    fs::write(src.join("evil/authorized_keys"), "key").unwrap();
    fs::write(src.join("file"), "overwritten").unwrap();
    let e = copy_in(&src.join("evil"), &root, &root.join("evil")).unwrap_err();
    assert!(e.to_string().contains("outside"), "{e}");
    assert!(copy_in(&src.join("file"), &root, &root.join("file")).is_err());
    assert!(
        copy_in(
            &src.join("evil/authorized_keys"),
            &root,
            &root.join("evil/k")
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(d.join("secret")).unwrap(), "host secret");
}

#[test]
fn copy_in_follows_links_inside_the_root_and_keeps_times_and_modes() {
    use std::os::unix::fs::PermissionsExt as _;
    let (root, d) = tmp("in-ok");
    fs::create_dir_all(root.join("vendor/nm")).unwrap();
    symlink("vendor/nm", root.join("node_modules")).unwrap();
    let src = d.join("src");
    fs::create_dir_all(src.join("node_modules/pkg")).unwrap();
    fs::write(src.join("node_modules/pkg/run"), "#!/bin/sh").unwrap();
    fs::set_permissions(
        src.join("node_modules/pkg/run"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    symlink("pkg/run", src.join("node_modules/bin")).unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::open(src.join("node_modules/pkg/run"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    copy_in(&src.join("node_modules"), &root, &root.join("node_modules")).unwrap();
    let m = fs::metadata(root.join("vendor/nm/pkg/run")).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o755);
    assert_eq!(m.modified().unwrap(), old);
    assert_eq!(
        fs::read_link(root.join("vendor/nm/bin")).unwrap(),
        Path::new("pkg/run")
    );
}

#[test]
fn remove_all_removes_a_link_not_its_target() {
    let (root, d) = tmp("rm");
    let outside = d.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), "").unwrap();
    symlink(&outside, root.join("3")).unwrap();
    remove_all(&root, &root.join("3")).unwrap();
    assert!(root.join("3").symlink_metadata().is_err());
    assert!(outside.join("keep").exists());
    remove_all(&root, &root.join("3")).unwrap();
}

/// A step still running swaps `d` between a directory and a link to `/`
/// while the engine copies it out: nothing outside the root ever comes out.
#[test]
fn copy_out_holds_against_a_racing_swap() {
    let (root, d) = tmp("race");
    let stop = Arc::new(AtomicBool::new(false));
    let swapper = {
        // `d` holds a file named `secret` too, with the host's contents.
        let (root, stop, outside) = (root.clone(), stop.clone(), d.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = fs::remove_file(root.join("d"));
                let _ = fs::create_dir(root.join("d"));
                let _ = fs::write(root.join("d/secret"), "fine");
                let _ = fs::remove_dir_all(root.join("d"));
                let _ = symlink(&outside, root.join("d"));
            }
        })
    };
    for i in 0..2000 {
        let stage = d.join(format!("stage-{}", i % 4));
        let _ = fs::remove_dir_all(&stage);
        let _ = copy_out(&root, &root.join("d/secret"), &stage.join("secret"));
        if let Ok(s) = fs::read_to_string(stage.join("secret")) {
            // "fine", or empty: caught while the swapper was writing it.
            assert_ne!(
                s, "host secret",
                "read the host's file through a swapped link"
            );
        }
    }
    stop.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
}

#[test]
fn a_fifo_is_refused_without_blocking() {
    let (root, d) = tmp("fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(root.join("v"))
        .status()
        .unwrap();
    assert!(status.success());
    let e = read_limited(&root, &root.join("v"), 16).unwrap_err();
    assert!(e.to_string().contains("isn't a regular file"), "{e}");
    copy_out(&root, &root, &d.join("out")).unwrap();
    assert!(!d.join("out/v").exists());
}
