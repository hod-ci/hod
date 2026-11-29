//! `Local`: the CLI's view of the checkout it runs in, checked against what
//! the git CLI says about the same repository.

use std::path::Path;
use std::process::Command;

use kiln_git::Local;

use crate::remote::Dir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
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

fn commit(dir: &Path, file: &str, body: &str) -> String {
    std::fs::write(dir.join(file), body).unwrap();
    git(dir, &["add", "--", file]);
    git(dir, &["commit", "--quiet", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A clone of a repository on `trunk`, with the clone's own `user.name`.
fn clone(tmp: &Path) -> std::path::PathBuf {
    let up = tmp.join("up");
    std::fs::create_dir(&up).unwrap();
    git(&up, &["init", "--quiet", "--initial-branch=trunk"]);
    git(&up, &["config", "user.name", "up"]);
    git(&up, &["config", "receive.denyCurrentBranch", "ignore"]);
    commit(&up, "a.txt", "one\n");
    let work = tmp.join("work");
    git(tmp, &["clone", "--quiet", up.to_str().unwrap(), "work"]);
    git(&work, &["config", "user.name", "Dev Eloper"]);
    work
}

#[test]
fn outside_a_repository_is_none() {
    let tmp = Dir::new();
    assert!(Local::discover(&tmp.0).is_none());
}

#[test]
fn reads_what_the_git_cli_reads() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    std::fs::create_dir(work.join("sub")).unwrap();
    let local = Local::discover(&work.join("sub")).unwrap();
    assert_eq!(
        local.toplevel().unwrap(),
        Path::new(&git(&work, &["rev-parse", "--show-toplevel"]))
            .canonicalize()
            .unwrap()
    );
    assert_eq!(local.head().unwrap(), git(&work, &["rev-parse", "HEAD"]));
    assert_eq!(local.branch().as_deref(), Some("trunk"));
    assert_eq!(local.upstream_branch().as_deref(), Some("trunk"));
    assert_eq!(local.user_name().as_deref(), Some("Dev Eloper"));
    assert_eq!(local.remote_names(), ["origin"]);
    assert_eq!(
        local.remote_url("origin").unwrap(),
        git(&work, &["remote", "get-url", "origin"])
    );
    assert_eq!(local.origin_default_branch().as_deref(), Some("trunk"));
    assert!(local.head_is_pushed());
}

#[test]
fn upstream_names_keep_their_slashes() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    git(&work, &["switch", "--quiet", "-c", "feature/x"]);
    git(&work, &["push", "--quiet", "-u", "origin", "feature/x"]);
    git(&work, &["switch", "--quiet", "-c", "local-name"]);
    git(
        &work,
        &["branch", "--quiet", "--set-upstream-to=origin/feature/x"],
    );
    let local = Local::discover(&work).unwrap();
    assert_eq!(local.branch().as_deref(), Some("local-name"));
    assert_eq!(local.upstream_branch().as_deref(), Some("feature/x"));
}

#[test]
fn an_unpushed_commit_is_not_pushed() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    commit(&work, "b.txt", "two\n");
    assert!(!Local::discover(&work).unwrap().head_is_pushed());
    git(&work, &["push", "--quiet", "origin", "trunk"]);
    assert!(Local::discover(&work).unwrap().head_is_pushed());
}

#[test]
fn detached_and_unborn_heads() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    git(&work, &["switch", "--quiet", "--detach"]);
    let local = Local::discover(&work).unwrap();
    assert_eq!(local.branch(), None);
    assert_eq!(local.upstream_branch(), None);
    assert!(local.head().is_some());

    let empty = tmp.0.join("empty");
    std::fs::create_dir(&empty).unwrap();
    git(&empty, &["init", "--quiet", "--initial-branch=main"]);
    let local = Local::discover(&empty).unwrap();
    assert_eq!(local.head(), None);
    assert_eq!(local.branch().as_deref(), Some("main"));
    assert!(!local.head_is_pushed());
}

#[test]
fn changed_since_diffs_from_the_merge_base() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    git(&work, &["switch", "--quiet", "-c", "topic"]);
    commit(&work, "b.txt", "two\n");
    git(&work, &["switch", "--quiet", "trunk"]);
    // A commit on the base after the branch left it doesn't count.
    commit(&work, "c.txt", "three\n");
    git(&work, &["switch", "--quiet", "topic"]);
    let local = Local::discover(&work).unwrap();
    assert_eq!(
        local.merge_base("trunk").unwrap().to_string(),
        git(&work, &["merge-base", "HEAD", "trunk"])
    );
    assert_eq!(local.changed_since("trunk").unwrap(), ["b.txt"]);
    assert_eq!(local.changed_since("no-such-branch"), None);
}

#[test]
fn ignored_paths_as_check_ignore() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    std::fs::write(work.join(".gitignore"), "out/\n*.log\n").unwrap();
    std::fs::create_dir(work.join("kept")).unwrap();
    commit(&work, "kept/file.txt", "x\n");
    let local = Local::discover(&work).unwrap();
    let top = local.toplevel().unwrap();
    // A directory pattern matches a directory that doesn't exist yet.
    assert!(local.is_ignored(&top.join("out")));
    assert!(local.is_ignored(&top.join("x.log")));
    assert!(!local.is_ignored(&top.join("results")));
    // Tracked paths are never ignored, even if a pattern matches them.
    std::fs::write(work.join(".gitignore"), "out/\n*.log\nkept/\n").unwrap();
    let local = Local::discover(&work).unwrap();
    assert!(!local.is_ignored(&top.join("kept")));
    assert!(!local.is_ignored(&top.join("kept/file.txt")));
    // Outside the work tree is never ignored.
    assert!(!local.is_ignored(&tmp.0.join("elsewhere")));
}

#[test]
fn a_linked_worktree_is_its_own_checkout() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    let linked = tmp.0.join("linked");
    git(
        &work,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    );
    let local = Local::discover(&linked).unwrap();
    assert_eq!(local.toplevel().unwrap(), linked.canonicalize().unwrap());
    assert_eq!(local.branch().as_deref(), Some("side"));
    assert_eq!(local.remote_names(), ["origin"]);
}

#[test]
fn an_unchanged_move_counts_once() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    commit(&work, "edited.txt", "before\n");
    git(&work, &["switch", "--quiet", "-c", "topic"]);
    git(&work, &["mv", "a.txt", "moved.txt"]);
    git(&work, &["mv", "edited.txt", "edited-moved.txt"]);
    std::fs::write(work.join("edited-moved.txt"), "after\n").unwrap();
    // An unchanged copy is an addition: copies aren't tracked.
    std::fs::write(work.join("copy.txt"), "one\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "--quiet", "-m", "moves"]);
    let local = Local::discover(&work).unwrap();
    assert_eq!(
        local.changed_since("trunk").unwrap(),
        ["copy.txt", "edited-moved.txt", "edited.txt", "moved.txt"]
    );
}

#[test]
fn a_pruned_upstream_is_no_upstream() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    git(&work, &["switch", "--quiet", "-c", "mine"]);
    git(&work, &["push", "--quiet", "-u", "origin", "mine:gone"]);
    assert_eq!(
        Local::discover(&work).unwrap().upstream_branch().as_deref(),
        Some("gone")
    );
    git(&tmp.0.join("up"), &["branch", "--quiet", "-D", "gone"]);
    git(&work, &["fetch", "--quiet", "--prune"]);
    let local = Local::discover(&work).unwrap();
    assert_eq!(local.upstream_branch(), None);
    assert_eq!(local.branch().as_deref(), Some("mine"));
}

#[test]
fn the_git_directory_is_not_the_work_tree() {
    let tmp = Dir::new();
    let work = clone(&tmp.0);
    let local = Local::discover(&work.join(".git")).unwrap();
    assert!(local.is_in_git_dir(&work.join(".git")));
    assert!(local.is_in_git_dir(&work.join(".git/refs")));
    assert!(!local.is_in_git_dir(&work));
}
