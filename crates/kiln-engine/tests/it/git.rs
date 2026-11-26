//! The source of a run from a git repository (kiln_engine::files::Source),
//! read through gitoxide, checked against what git itself says.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use kiln_engine::Source;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kiln-engine-git-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (p, c) in files {
        let p = root.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, c).unwrap();
    }
}

/// A repository with tracked, ignored, untracked and deleted files.
fn repo(dir: &Path, init: &[&str]) {
    let mut args = vec!["init", "--quiet", "-b", "main"];
    args.extend(init);
    git_in(dir, &args);
    write(
        dir,
        &[
            (".gitignore", "*.log\nbuild/\n"),
            ("src/a.rs", "a"),
            ("src/gone.rs", "gone"),
            ("docs/x.md", "x"),
        ],
    );
    git_in(dir, &["add", "."]);
    git_in(dir, &["commit", "--quiet", "-m", "first"]);
    git_in(
        dir,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/acme/app.git",
        ],
    );
    write(
        dir,
        &[
            ("src/new.rs", "new"),
            ("deep/er/new.txt", "n"),
            ("out.log", "ignored"),
            ("build/x", "ignored"),
            ("src/a.rs", "edited"),
            ("private.txt", "excluded"),
        ],
    );
    fs::write(dir.join(".git/info/exclude"), "private.txt\n").unwrap();
    fs::remove_file(dir.join("src/gone.rs")).unwrap();
}

/// `git ls-files --cached --others --exclude-standard`, minus deleted files.
fn ls_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = git_in(
        dir,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )
    .lines()
    .map(PathBuf::from)
    .filter(|p| dir.join(p).symlink_metadata().is_ok())
    .collect();
    v.sort();
    v
}

#[test]
fn lists_what_git_lists() {
    let d = tmp("list");
    repo(&d, &[]);
    let s = Source::from_git(&d).unwrap();
    assert_eq!(s.files, ls_files(&d));
    assert!(s.files.contains(&PathBuf::from("deep/er/new.txt")));
    assert!(!s.files.contains(&PathBuf::from("out.log")));
    assert!(!s.files.contains(&PathBuf::from("private.txt")));
    assert!(!s.files.contains(&PathBuf::from("src/gone.rs")));
    assert_eq!(s.git_dir, Some(d.join(".git").canonicalize().unwrap()));

    // From a directory below the top: paths relative to it.
    let sub = Source::from_git(&d.join("src")).unwrap();
    assert_eq!(sub.files, ls_files(&d.join("src")));
    assert_eq!(sub.files, [PathBuf::from("a.rs"), PathBuf::from("new.rs")]);
    let _ = fs::remove_dir_all(&d);
}

/// Git, run on a snapshot: its source copy as the work tree.
fn in_copy(copy: &Source, args: &[&str]) -> String {
    let git_dir = copy.git_dir.as_ref().unwrap();
    let mut all = vec![
        "--git-dir".to_string(),
        git_dir.to_string_lossy().into_owned(),
        "--work-tree".to_string(),
        copy.root.to_string_lossy().into_owned(),
    ];
    all.extend(args.iter().map(|a| a.to_string()));
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    git_in(&copy.root, &all)
}

/// The snapshot looks to git as the original did.
fn check_snapshot(work: &Path, name: &str) {
    let src = Source::from_git(work).unwrap();
    let dir = tmp(&format!("{name}-copy"));
    let (copy, warning) = src.snapshot(&dir).unwrap();
    assert_eq!(warning, None);
    assert_eq!(copy.git_dir.as_deref(), Some(dir.join("git").as_path()));
    for args in [
        &["rev-parse", "HEAD"][..],
        &["symbolic-ref", "HEAD"],
        &["status", "--porcelain"],
        &["remote", "get-url", "origin"],
        &["log", "--format=%s"],
    ] {
        assert_eq!(
            in_copy(&copy, args),
            git_in(work, args),
            "{name}: git {args:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn snapshots_look_like_the_original_to_git() {
    let d = tmp("snap");
    repo(&d, &[]);
    check_snapshot(&d, "plain");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn snapshots_of_a_split_index() {
    let d = tmp("split");
    repo(&d, &[]);
    git_in(&d, &["update-index", "--split-index"]);
    git_in(&d, &["add", "src/new.rs"]);
    check_snapshot(&d, "split");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn snapshots_of_a_linked_worktree() {
    let d = tmp("wt");
    let main = d.join("main");
    fs::create_dir_all(&main).unwrap();
    repo(&main, &[]);
    git_in(&main, &["add", "."]);
    git_in(&main, &["commit", "--quiet", "-m", "second"]);
    let wt = d.join("wt");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "feature",
            wt.to_str().unwrap(),
        ],
    );
    write(&wt, &[("feature.txt", "f")]);
    git_in(&wt, &["add", "feature.txt"]);
    git_in(&wt, &["commit", "--quiet", "-m", "on feature"]);
    write(&wt, &[("staged.txt", "s")]);
    git_in(&wt, &["add", "staged.txt"]);
    check_snapshot(&wt, "worktree");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn snapshots_of_reftable_repositories() {
    let d = tmp("reftable");
    repo(&d, &["--ref-format=reftable"]);
    check_snapshot(&d, "reftable");

    // A reftable worktree's HEAD is in the main worktree's tables: jobs see
    // the original git directory instead, with a warning.
    let wt = tmp("reftable-wt");
    let _ = fs::remove_dir_all(&wt);
    git_in(
        &d,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "feature",
            wt.to_str().unwrap(),
        ],
    );
    let src = Source::from_git(&wt).unwrap();
    let dir = tmp("reftable-wt-copy");
    let (copy, warning) = src.snapshot(&dir).unwrap();
    assert!(warning.unwrap().contains("reftable"));
    assert_eq!(copy.git_dir, src.git_dir);
    for p in [&d, &wt, &dir] {
        let _ = fs::remove_dir_all(p);
    }
}

/// Only a git directory's own `objects` is hard-linked: a branch named
/// `objects/x` (its ref and reflog) is copied, so the job's git can't
/// change the original's.
#[test]
fn branches_named_like_git_directories_are_copied() {
    use std::os::unix::fs::MetadataExt;
    let d = tmp("names");
    repo(&d, &[]);
    git_in(&d, &["branch", "objects/x"]);
    git_in(&d, &["branch", "worktrees/y"]);
    let src = Source::from_git(&d).unwrap();
    let dir = tmp("names-copy");
    let (copy, warning) = src.snapshot(&dir).unwrap();
    assert_eq!(warning, None);
    let rel = "logs/refs/heads/objects/x";
    let (a, b) = (
        fs::metadata(d.join(".git").join(rel)).unwrap(),
        fs::metadata(dir.join("git").join(rel)).unwrap(),
    );
    assert_ne!(a.ino(), b.ino(), "the reflog is a copy");
    assert_eq!(
        in_copy(&copy, &["branch", "--format=%(refname:short)"]),
        git_in(&d, &["branch", "--format=%(refname:short)"])
    );
    let _ = fs::remove_dir_all(&d);
    let _ = fs::remove_dir_all(&dir);
}
