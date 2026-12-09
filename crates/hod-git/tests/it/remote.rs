use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hod_git::gix::ObjectId;
use hod_git::{Fetch, Http, Interrupt, Session};

/// A temporary directory, deleted on drop.
pub(crate) struct Dir(pub(crate) PathBuf);

impl Dir {
    pub(crate) fn new() -> Dir {
        let d = std::env::temp_dir().join(format!(
            "hod-git-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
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

/// A repository on branch `trunk` with two commits; returns the second's SHA.
fn source(dir: &Path) -> String {
    git(dir, &["init", "--quiet", "--initial-branch=trunk"]);
    git(dir, &["config", "uploadpack.allowFilter", "true"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "one"]);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/b.sh"), "#!/bin/sh\necho hi\n").unwrap();
    std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["update-index", "--chmod=+x", "sub/b.sh"]);
    git(dir, &["commit", "--quiet", "-m", "two"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn http() -> Http {
    Http::new(hod_git::tls_config(None).unwrap())
}

fn soon() -> Interrupt {
    Interrupt::at(Instant::now() + Duration::from_secs(30))
}

fn url(dir: &Path) -> String {
    format!("file://{}", dir.display())
}

#[test]
fn lists_head_and_branches() {
    let src = Dir::new();
    let sha = source(&src.0);
    let i = soon();
    let mut s = Session::connect(&url(&src.0), &http(), &i).unwrap();
    let refs = s.ls_refs(&["HEAD", "refs/heads/"]).unwrap();
    let head = refs.iter().find(|r| r.name == "HEAD").unwrap();
    assert_eq!(head.target.as_deref(), Some("refs/heads/trunk"));
    assert_eq!(head.id.to_string(), sha);
    let trunk = refs.iter().find(|r| r.name == "refs/heads/trunk").unwrap();
    assert_eq!(trunk.id.to_string(), sha);
    assert!(
        refs.iter()
            .all(|r| r.name == "HEAD" || r.name.starts_with("refs/heads/"))
    );

    // A full ref name is a prefix too, of itself.
    let mut s = Session::connect(&url(&src.0), &http(), &i).unwrap();
    let refs = s.ls_refs(&["HEAD", "refs/heads/trunk"]).unwrap();
    let names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["HEAD", "refs/heads/trunk"]);
}

#[test]
fn fetches_a_commit_without_blobs_then_one_blob() {
    let src = Dir::new();
    let sha = source(&src.0);
    let blob = git(&src.0, &["rev-parse", "HEAD:a.txt"]);
    let dst = Dir::new();
    let repo = hod_git::init_bare(&dst.0.join("r")).unwrap();
    let i = soon();
    let id = ObjectId::from_hex(sha.as_bytes()).unwrap();
    Session::connect(&url(&src.0), &http(), &i)
        .unwrap()
        .fetch(
            &repo,
            &[id],
            Fetch {
                depth: std::num::NonZeroU32::new(1),
                no_blobs: true,
            },
            &i,
        )
        .unwrap();
    let commit = repo.find_commit(id).unwrap();
    let tree = commit.tree().unwrap();
    let entry = tree.find_entry("a.txt").unwrap();
    assert_eq!(entry.oid().to_string(), blob);
    assert!(!repo.has_object(entry.oid()), "the blob came too");
    // Shallow: the parent isn't there.
    assert!(!repo.has_object(commit.parent_ids().next().unwrap()));

    let blob_id = entry.oid().to_owned();
    Session::connect(&url(&src.0), &http(), &i)
        .unwrap()
        .fetch(&repo, &[blob_id], Fetch::default(), &i)
        .unwrap();
    assert_eq!(repo.find_blob(blob_id).unwrap().data, b"one\n");
}

#[test]
fn checks_out_a_commit_git_reads_as_a_clone() {
    let src = Dir::new();
    let sha = source(&src.0);
    let dst = Dir::new();
    let work = dst.0.join("w");
    let repo = hod_git::init(&work).unwrap();
    let i = soon();
    let id = ObjectId::from_hex(sha.as_bytes()).unwrap();
    Session::connect(&url(&src.0), &http(), &i)
        .unwrap()
        .fetch(
            &repo,
            &[id],
            Fetch {
                depth: std::num::NonZeroU32::new(1),
                no_blobs: false,
            },
            &i,
        )
        .unwrap();
    hod_git::checkout_detached(&repo, id, &i).unwrap();
    hod_git::add_origin(&repo, "https://example.com/acme/app.git").unwrap();

    assert_eq!(
        std::fs::read_to_string(work.join("a.txt")).unwrap(),
        "one\n"
    );
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(work.join("sub/b.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "b.sh is executable");
    assert_eq!(
        std::fs::read_link(work.join("link")).unwrap(),
        Path::new("a.txt")
    );
    // The job's own git sees a clean, detached, shallow clone.
    assert_eq!(git(&work, &["status", "--porcelain"]), "");
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), sha);
    assert_eq!(git(&work, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    assert_eq!(
        git(&work, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    assert_eq!(
        git(&work, &["remote", "get-url", "origin"]),
        "https://example.com/acme/app.git"
    );
    assert_eq!(
        git(&work, &["config", "remote.origin.fetch"]),
        "+refs/heads/*:refs/remotes/origin/*"
    );
    git(&work, &["fsck", "--connectivity-only"]);
}

#[test]
fn a_missing_commit_is_an_error() {
    let src = Dir::new();
    source(&src.0);
    let dst = Dir::new();
    let repo = hod_git::init_bare(&dst.0.join("r")).unwrap();
    let i = soon();
    let id = ObjectId::from_hex("1".repeat(40).as_bytes()).unwrap();
    let err = Session::connect(&url(&src.0), &http(), &i)
        .unwrap()
        .fetch(&repo, &[id], Fetch::default(), &i)
        .unwrap_err();
    // Over file://, `git upload-pack` can refuse the unknown want and exit
    // before the client has sent the rest of its request, which then meets a
    // closed pipe before "not our ref" is read (CI run hod#9). Either way the
    // fetch fails.
    let err = err.to_string();
    assert!(
        err.starts_with("the remote says: upload-pack: not our ref") || err.contains("Broken pipe"),
        "{err}"
    );
}
