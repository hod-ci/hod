//! Fetching pipeline files with git, from a local fixture repository.

use hod_server::git::{Error, Git};
use hod_server::testing::GitRepo as Fixture;

const PIPELINE: &str = "version: 0\njobs:\n  a:\n    steps: [{run: x}]\n";

#[tokio::test]
async fn fetches_the_pipeline_at_a_commit() {
    let repo = Fixture::new("fetch", &[(".hod/pipeline.yaml", PIPELINE)]);
    let first = repo.git(&["rev-parse", "HEAD"]);
    let second = repo.commit(&[(".hod/pipeline.yaml", "version: 0\n# changed\n")]);
    let git = Git::new(&["file".into()]);

    let f = git.fetch_pipeline(&repo.url(), &first, "").await.unwrap();
    assert_eq!(f.pipeline, PIPELINE);
    assert_eq!(f.default_branch, "trunk");
    assert_eq!(f.git_ref, "refs/heads/trunk");

    let f = git
        .fetch_pipeline(&repo.url(), &second, "refs/tags/v1")
        .await
        .unwrap();
    assert!(f.pipeline.contains("# changed"));
    assert_eq!(f.git_ref, "refs/tags/v1");
    let f = git
        .fetch_pipeline(&repo.url(), &second, "feature/x")
        .await
        .unwrap();
    assert_eq!(f.git_ref, "refs/heads/feature/x");
}

/// Remotes that can filter send commits and trees only: the pipeline file
/// comes in a fetch of its own, and changed files come from trees alone.
#[tokio::test]
async fn fetches_without_blobs_from_remotes_that_filter() {
    let repo = Fixture::new(
        "filter",
        &[(".hod/pipeline.yaml", PIPELINE), ("src/a.rs", "a")],
    );
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    let after = repo.commit(&[("src/b.rs", "b"), ("docs/c.md", "c")]);
    let git = Git::new(&["file".into()]);
    let f = git
        .fetch(&hod_server::git::Request {
            repo_url: &repo.url(),
            sha: &after,
            git_ref: "trunk",
            diff: &hod_forge::DiffBase::Before(before),
            peel_tag: false,
            default_branch: "",
            pull_request: false,
            tip_only: false,
        })
        .await
        .unwrap();
    assert_eq!(f.pipeline, PIPELINE);
    assert_eq!(f.changed_files, ["docs/c.md", "src/b.rs"]);
    assert_eq!(f.changed_note, None);
}

/// A file moved unchanged counts under its new path only, and the server
/// can tell without the blobs: renames are matched by object id. A file
/// moved and edited counts under both paths.
#[tokio::test]
async fn an_unchanged_move_counts_once_without_blobs() {
    let repo = Fixture::new(
        "renames",
        &[
            (".hod/pipeline.yaml", PIPELINE),
            ("old/same.rs", "same"),
            ("old/edited.rs", "before"),
        ],
    );
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    std::fs::rename(repo.dir.join("old"), repo.dir.join("new")).unwrap();
    let after = repo.commit(&[("new/edited.rs", "after")]);
    let git = Git::new(&["file".into()]);
    let f = git
        .fetch(&hod_server::git::Request {
            repo_url: &repo.url(),
            sha: &after,
            git_ref: "trunk",
            diff: &hod_forge::DiffBase::Before(before),
            peel_tag: false,
            default_branch: "",
            pull_request: false,
            tip_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        f.changed_files,
        ["new/edited.rs", "new/same.rs", "old/edited.rs"]
    );
    assert_eq!(f.changed_note, None);
}

/// The local components a pipeline uses come with it: their
/// `component.yaml`, and what each path under them is, even from a remote
/// that filters blobs.
#[tokio::test]
async fn fetches_the_components_the_pipeline_uses() {
    use hod_pipeline::{FileKind, Files};
    let pipeline = "version: 0\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/tool\n      - uses: ./.hod/components/gone\n";
    let repo = Fixture::new(
        "components",
        &[
            (".hod/pipeline.yaml", pipeline),
            (".hod/components/tool/component.yaml", "name: tool\n"),
            (".hod/components/tool/bin/run", "#!/bin/sh\n"),
            (".hod/components/other/component.yaml", "name: other\n"),
        ],
    );
    repo.git(&["update-index", "--chmod=+x", ".hod/components/tool/bin/run"]);
    repo.git(&["commit", "--quiet", "-m", "x"]);
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(
        c.read(".hod/components/tool/component.yaml").unwrap(),
        Some(b"name: tool\n".to_vec())
    );
    assert_eq!(c.kind(".hod/components/tool"), Some(FileKind::Dir));
    assert_eq!(
        c.kind(".hod/components/tool/bin/run"),
        Some(FileKind::Executable)
    );
    // Only what the pipeline uses.
    assert_eq!(c.kind(".hod/components/other/component.yaml"), None);
    assert_eq!(c.kind(".hod/components/gone"), None);
}

/// A local template comes with the components its own steps use, which
/// only its component.yaml names.
#[tokio::test]
async fn fetches_the_components_a_template_uses() {
    use hod_pipeline::{FileKind, Files};
    let pipeline = "version: 0\njobs:\n  svc:\n    uses: ./.hod/components/svc\n";
    let template = "name: svc\njobs:\n  j:\n    steps: [{uses: ./.hod/components/tool}]\n";
    let repo = Fixture::new(
        "template",
        &[
            (".hod/pipeline.yaml", pipeline),
            (".hod/components/svc/component.yaml", template),
            (".hod/components/tool/component.yaml", "name: tool\n"),
            (".hod/components/other/component.yaml", "name: other\n"),
        ],
    );
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(
        c.read(".hod/components/svc/component.yaml").unwrap(),
        Some(template.as_bytes().to_vec())
    );
    assert_eq!(
        c.read(".hod/components/tool/component.yaml").unwrap(),
        Some(b"name: tool\n".to_vec())
    );
    assert_eq!(c.kind(".hod/components/other"), None);
    assert_eq!(c.kind(".hod/components/tool"), Some(FileKind::Dir));
}

/// A tag ref with no SHA (a manual run of `refs/tags/v1`) runs the commit an
/// annotated tag points to, not the tag object.
#[tokio::test]
async fn an_annotated_tag_ref_runs_its_commit() {
    let repo = Fixture::new("annotated", &[(".hod/pipeline.yaml", PIPELINE)]);
    let commit = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["tag", "-a", "v9", "-m", "release"]);
    let git = Git::new(&["file".into()]);
    let f = git
        .fetch_pipeline(&repo.url(), "", "refs/tags/v9")
        .await
        .unwrap();
    assert_eq!(f.sha, commit);
    assert_eq!(f.pipeline, PIPELINE);
}

/// A manual run's commit must be its ref's tip: otherwise any commit the
/// forge serves could run as main, with main's secrets, OIDC claims and
/// cache scope (KIL-196).
#[tokio::test]
async fn tip_only_refuses_a_commit_that_isnt_the_refs_tip() {
    let repo = Fixture::new("tip-only", &[(".hod/pipeline.yaml", PIPELINE)]);
    let old = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["tag", "-a", "v1", "-m", "release"]);
    let tip = repo.commit(&[("a", "a")]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    let side = repo.commit(&[("b", "b")]);
    repo.git(&["checkout", "-q", "trunk"]);
    let git = Git::new(&["file".into()]);
    let fetch = async |sha: &str, git_ref: &str| {
        git.fetch(&hod_server::git::Request {
            repo_url: &repo.url(),
            sha,
            git_ref,
            diff: &hod_forge::DiffBase::None,
            peel_tag: false,
            default_branch: "",
            pull_request: false,
            tip_only: true,
        })
        .await
    };
    let refused = |r: Result<hod_server::git::Fetched, Error>| match r {
        Err(Error::Invalid(m)) => m,
        r => panic!("not refused: {r:?}"),
    };

    assert_eq!(fetch(&tip, "trunk").await.unwrap().sha, tip);
    assert_eq!(fetch(&tip, "").await.unwrap().git_ref, "refs/heads/trunk");
    assert_eq!(fetch("", "trunk").await.unwrap().sha, tip);
    // An annotated tag's tip is its commit.
    assert_eq!(fetch(&old, "refs/tags/v1").await.unwrap().sha, old);

    let m = refused(fetch(&old, "trunk").await);
    assert_eq!(
        m,
        format!(
            "commit {} is not the tip of refs/heads/trunk (at {}): a manual run runs a ref's current commit; pass only the ref, or push the commit to it",
            &old[..7],
            &tip[..7]
        )
    );
    // Another branch's commit can't pose as the default branch, named or not.
    refused(fetch(&side, "trunk").await);
    refused(fetch(&side, "").await);
    refused(fetch(&tip, "refs/tags/v1").await);
    assert_eq!(
        refused(fetch(&tip, "nope").await),
        "refs/heads/nope doesn't exist"
    );
}

#[tokio::test]
async fn reports_what_is_missing() {
    let repo = Fixture::new("missing", &[("README", "no pipeline here")]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let git = Git::new(&["file".into()]);

    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert_eq!(
        e,
        Error::NoPipeline(format!("no .hod/pipeline.yaml at commit {sha}"))
    );

    let e = git
        .fetch_pipeline(&repo.url(), &"0".repeat(40), "")
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::Fetch(m) if m.starts_with("fetching commit")),
        "{e:?}"
    );

    let e = git
        .fetch_pipeline(&repo.url(), &sha, "bad..ref")
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Invalid(_)), "{e:?}");

    let missing = format!("file://{}/nope", repo.path().display());
    let e = git.fetch_pipeline(&missing, &sha, "").await.unwrap_err();
    assert!(matches!(e, Error::Fetch(_)), "{e:?}");

    // file:// is refused unless configured.
    let e = Git::new(&["https".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Invalid(_)), "{e:?}");
}

#[tokio::test]
async fn a_pipeline_file_that_cant_be_used_is_a_pipeline_error() {
    let repo = Fixture::new("unusable", &[(".hod/pipeline.yaml/x", "a directory")]);
    let git = Git::new(&["file".into()]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert!(matches!(e, Error::NoPipeline(_)), "{e:?}");

    repo.git(&["rm", "--quiet", "-r", ".hod"]);
    let big = "#".repeat((1 << 20) + 1);
    let sha = repo.commit(&[(".hod/pipeline.yaml", &big)]);
    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert!(
        matches!(&e, Error::Pipeline(m) if m.contains("larger than")),
        "{e:?}"
    );

    std::fs::write(
        repo.path().join(".hod/pipeline.yaml"),
        b"version: 0\n\xff\n",
    )
    .unwrap();
    repo.git(&["commit", "--quiet", "-am", "not utf-8"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert!(
        matches!(&e, Error::Pipeline(m) if m.contains("UTF-8")),
        "{e:?}"
    );
}

/// Symlinks in a component come with their targets inside the repository,
/// so the server resolves them as `hod local run` does.
#[tokio::test]
async fn fetches_the_links_in_components_and_their_targets() {
    use hod_pipeline::{FileKind, Files};
    let pipeline =
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/tool\n";
    let repo = Fixture::new(
        "component-links",
        &[
            (".hod/pipeline.yaml", pipeline),
            (
                ".hod/components/tool/component.yaml",
                "name: tool\nruns: job\nentrypoint: run\n",
            ),
            (".hod/components/tool/bin/tool", "#!/bin/sh\n"),
            ("scripts/common.sh", "echo hi\n"),
        ],
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let tool = repo.dir.join(".hod/components/tool/bin/tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::os::unix::fs::symlink("bin/tool", repo.dir.join(".hod/components/tool/run")).unwrap();
    std::os::unix::fs::symlink(
        "../../../scripts/common.sh",
        repo.dir.join(".hod/components/tool/common.sh"),
    )
    .unwrap();
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "links"]);
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(c.kind(".hod/components/tool/run"), Some(FileKind::Link));
    assert_eq!(
        c.link(".hod/components/tool/run").as_deref(),
        Some("bin/tool")
    );
    assert_eq!(
        hod_pipeline::files::resolve(c, ".hod/components/tool/common.sh").unwrap(),
        Some(("scripts/common.sh".into(), FileKind::File))
    );
    // The checker runs wasm, which can't run on a tokio thread.
    let c = c.clone();
    std::thread::spawn(move || {
        let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
        hod_pipeline::compile_with_files(".hod/pipeline.yaml", pipeline, &c, &mut checker)
            .unwrap_or_else(|d| panic!("{d}"));
    })
    .join()
    .unwrap();
}

/// Group files (`from:`) come with the pipeline, through symlinks too, and
/// so do the local components they use and `hod.lock` for the published
/// ones; nothing else under `.hod/jobs/` does.
#[tokio::test]
async fn fetches_group_files_and_what_they_use() {
    use hod_pipeline::{FileKind, Files};
    let pipeline = "version: 0\non: [push]\njobs:\n  test:\n    from: ./.hod/jobs/test.yaml\n  lint:\n    from: [./.hod/jobs/alias.yaml, ./.hod/jobs/shared/lint.yaml]\n";
    let test = "jobs:\n  unit:\n    steps:\n      - uses: ./.hod/components/tool\n      - uses: hod/hello@v1\n";
    let lint = "jobs:\n  clippy:\n    steps: [{run: cargo clippy}]\n";
    let shared = "jobs:\n  fmt:\n    steps: [{run: cargo fmt}]\n";
    let repo = Fixture::new(
        "groups",
        &[
            (".hod/pipeline.yaml", pipeline),
            (".hod/jobs/test.yaml", test),
            (".hod/jobs/lint.yaml", lint),
            (".hod/jobs/unused.yaml", "jobs: {}\n"),
            (".hod/lib/lint.yaml", shared),
            (
                ".hod/components/tool/component.yaml",
                "name: tool\nruns: job\nentrypoint: run\nshell: sh\n",
            ),
            (".hod/components/tool/run", "true\n"),
            ("hod.lock", "components: {}\n"),
        ],
    );
    std::os::unix::fs::symlink("lint.yaml", repo.dir.join(".hod/jobs/alias.yaml")).unwrap();
    std::os::unix::fs::symlink("../lib", repo.dir.join(".hod/jobs/shared")).unwrap();
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "groups"]);
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(
        c.read(".hod/jobs/test.yaml").unwrap(),
        Some(test.as_bytes().to_vec())
    );
    assert_eq!(c.read(".hod/jobs/lint.yaml").unwrap(), Some(lint.into()));
    assert_eq!(c.link(".hod/jobs/alias.yaml").as_deref(), Some("lint.yaml"));
    assert_eq!(
        hod_pipeline::files::resolve(c, ".hod/jobs/shared/lint.yaml").unwrap(),
        Some((".hod/lib/lint.yaml".into(), FileKind::File))
    );
    assert_eq!(c.read(".hod/lib/lint.yaml").unwrap(), Some(shared.into()));
    assert!(
        c.read(".hod/components/tool/component.yaml")
            .unwrap()
            .is_some()
    );
    assert!(c.read("hod.lock").unwrap().is_some(), "the lock comes too");
    assert_eq!(c.kind(".hod/jobs/unused.yaml"), None);
}

#[tokio::test]
async fn refuses_too_many_group_files() {
    let mut pipeline = String::from("version: 0\non: [push]\njobs:\n");
    for i in 0..=hod_pipeline::MAX_GROUP_FILES {
        pipeline.push_str(&format!("  g{i}:\n    from: ./.hod/jobs/g{i}.yaml\n"));
    }
    let repo = Fixture::new("too-many-groups", &[(".hod/pipeline.yaml", &pipeline)]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let err = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&err, Error::Pipeline(m) if m.contains("more than 64 group files")),
        "{err}"
    );
}

/// A link to a directory on the way to a group file (`.hod/jobs/ci -> .`)
/// still brings the file it leads to.
#[tokio::test]
async fn fetches_a_group_file_through_a_link_to_its_own_directory() {
    let pipeline = "version: 0\non: [push]\njobs:\n  t:\n    from: ./.hod/jobs/ci/test.yaml\n";
    let test = "jobs:\n  unit:\n    steps: [{run: x}]\n";
    let repo = Fixture::new(
        "group-self-link",
        &[
            (".hod/pipeline.yaml", pipeline),
            (".hod/jobs/test.yaml", test),
        ],
    );
    std::os::unix::fs::symlink(".", repo.dir.join(".hod/jobs/ci")).unwrap();
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "link"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    use hod_pipeline::Files;
    assert_eq!(
        f.components.read(".hod/jobs/test.yaml").unwrap(),
        Some(test.as_bytes().to_vec())
    );
}

/// The git proxy sends the forge's credential only for a repository under
/// the credential's URL, at a `/`: one owner's credential (`…/acme`) doesn't
/// cover another owner whose name starts the same (`…/acme-evil/…`).
#[tokio::test]
async fn the_proxy_sends_a_credential_only_under_its_url() {
    use hod_server::testing::{TestForge, TestOptions, TestServer};
    use serde_json::json;

    use crate::runners::Runner;

    let forge = TestForge::new();
    let Some(s) = TestServer::start_opts(TestOptions {
        forge: Some(forge.clone()),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n";
    let repo = forge.repo("acme-evil", "app", &[(".hod/pipeline.yaml", pipeline)]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    s.create_run(json!({
        "repo_url": forge.clone_url("acme-evil", "app"),
        "sha": sha,
        "ref": "refs/heads/trunk",
    }))
    .await;
    let job = Runner::register(&s, &[]).await.take().await;
    let refs = async || {
        let r = hod_tls::client()
            .get(format!(
                "{}/git/{}/info/refs?service=git-upload-pack",
                s.url, job.job_id
            ))
            .bearer_auth(&job.job_token)
            .send()
            .await
            .unwrap();
        (r.status(), r.text().await.unwrap())
    };
    const REFUSED: &str = "the job's repository isn't on the server's forge";
    let owner_url = |owner: &str| {
        let url = forge.clone_url(owner, "app");
        url.strip_suffix("/app.git").unwrap().to_string()
    };

    // The forge's own credential, and the owner's: on past the check, to
    // the file:// upstream, which then fails.
    for auth_url in [None, Some(owner_url("acme-evil"))] {
        *forge.auth_url.lock().unwrap() = auth_url.clone();
        let (status, body) = refs().await;
        assert_eq!(
            status,
            reqwest::StatusCode::BAD_GATEWAY,
            "{auth_url:?}: {body}"
        );
        assert!(
            body.contains("the forge didn't answer"),
            "{auth_url:?}: {body}"
        );
    }
    // Another owner's whose name is a prefix of this one's: refused.
    *forge.auth_url.lock().unwrap() = Some(owner_url("acme"));
    let (status, body) = refs().await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains(REFUSED), "{body}");
}
