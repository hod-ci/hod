//! Fetching pipeline files with git, from a local fixture repository.

use kiln_server::git::{Error, Git};
use kiln_server::testing::GitRepo as Fixture;

const PIPELINE: &str = "version: 0\njobs:\n  a:\n    steps: [{run: x}]\n";

#[tokio::test]
async fn fetches_the_pipeline_at_a_commit() {
    let repo = Fixture::new("fetch", &[(".kiln/pipeline.yaml", PIPELINE)]);
    let first = repo.git(&["rev-parse", "HEAD"]);
    let second = repo.commit(&[(".kiln/pipeline.yaml", "version: 0\n# changed\n")]);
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
        &[(".kiln/pipeline.yaml", PIPELINE), ("src/a.rs", "a")],
    );
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    let after = repo.commit(&[("src/b.rs", "b"), ("docs/c.md", "c")]);
    let git = Git::new(&["file".into()]);
    let f = git
        .fetch(&kiln_server::git::Request {
            repo_url: &repo.url(),
            sha: &after,
            git_ref: "trunk",
            diff: &kiln_forge::DiffBase::Before(before),
            peel_tag: false,
            default_branch: "",
            pull_request: false,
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
            (".kiln/pipeline.yaml", PIPELINE),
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
        .fetch(&kiln_server::git::Request {
            repo_url: &repo.url(),
            sha: &after,
            git_ref: "trunk",
            diff: &kiln_forge::DiffBase::Before(before),
            peel_tag: false,
            default_branch: "",
            pull_request: false,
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
    use kiln_pipeline::{FileKind, Files};
    let pipeline = "version: 0\njobs:\n  a:\n    steps:\n      - uses: ./.kiln/components/tool\n      - uses: ./.kiln/components/gone\n";
    let repo = Fixture::new(
        "components",
        &[
            (".kiln/pipeline.yaml", pipeline),
            (".kiln/components/tool/component.yaml", "name: tool\n"),
            (".kiln/components/tool/bin/run", "#!/bin/sh\n"),
            (".kiln/components/other/component.yaml", "name: other\n"),
        ],
    );
    repo.git(&[
        "update-index",
        "--chmod=+x",
        ".kiln/components/tool/bin/run",
    ]);
    repo.git(&["commit", "--quiet", "-m", "x"]);
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(
        c.read(".kiln/components/tool/component.yaml").unwrap(),
        Some(b"name: tool\n".to_vec())
    );
    assert_eq!(c.kind(".kiln/components/tool"), Some(FileKind::Dir));
    assert_eq!(
        c.kind(".kiln/components/tool/bin/run"),
        Some(FileKind::Executable)
    );
    // Only what the pipeline uses.
    assert_eq!(c.kind(".kiln/components/other/component.yaml"), None);
    assert_eq!(c.kind(".kiln/components/gone"), None);
}

/// A local template comes with the components its own steps use, which
/// only its component.yaml names.
#[tokio::test]
async fn fetches_the_components_a_template_uses() {
    use kiln_pipeline::{FileKind, Files};
    let pipeline = "version: 0\njobs:\n  svc:\n    uses: ./.kiln/components/svc\n";
    let template = "name: svc\njobs:\n  j:\n    steps: [{uses: ./.kiln/components/tool}]\n";
    let repo = Fixture::new(
        "template",
        &[
            (".kiln/pipeline.yaml", pipeline),
            (".kiln/components/svc/component.yaml", template),
            (".kiln/components/tool/component.yaml", "name: tool\n"),
            (".kiln/components/other/component.yaml", "name: other\n"),
        ],
    );
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let f = Git::new(&["file".into()])
        .fetch_pipeline(&repo.url(), &sha, "")
        .await
        .unwrap();
    let c = &f.components;
    assert_eq!(
        c.read(".kiln/components/svc/component.yaml").unwrap(),
        Some(template.as_bytes().to_vec())
    );
    assert_eq!(
        c.read(".kiln/components/tool/component.yaml").unwrap(),
        Some(b"name: tool\n".to_vec())
    );
    assert_eq!(c.kind(".kiln/components/other"), None);
    assert_eq!(c.kind(".kiln/components/tool"), Some(FileKind::Dir));
}

/// A tag ref with no SHA (a manual run of `refs/tags/v1`) runs the commit an
/// annotated tag points to, not the tag object.
#[tokio::test]
async fn an_annotated_tag_ref_runs_its_commit() {
    let repo = Fixture::new("annotated", &[(".kiln/pipeline.yaml", PIPELINE)]);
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

#[tokio::test]
async fn reports_what_is_missing() {
    let repo = Fixture::new("missing", &[("README", "no pipeline here")]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let git = Git::new(&["file".into()]);

    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert_eq!(
        e,
        Error::NoPipeline(format!("no .kiln/pipeline.yaml at commit {sha}"))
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
    let repo = Fixture::new("unusable", &[(".kiln/pipeline.yaml/x", "a directory")]);
    let git = Git::new(&["file".into()]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert!(matches!(e, Error::NoPipeline(_)), "{e:?}");

    repo.git(&["rm", "--quiet", "-r", ".kiln"]);
    let big = "#".repeat((1 << 20) + 1);
    let sha = repo.commit(&[(".kiln/pipeline.yaml", &big)]);
    let e = git.fetch_pipeline(&repo.url(), &sha, "").await.unwrap_err();
    assert!(
        matches!(&e, Error::Pipeline(m) if m.contains("larger than")),
        "{e:?}"
    );

    std::fs::write(
        repo.path().join(".kiln/pipeline.yaml"),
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
/// so the server resolves them as `kiln local run` does.
#[tokio::test]
async fn fetches_the_links_in_components_and_their_targets() {
    use kiln_pipeline::{FileKind, Files};
    let pipeline =
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.kiln/components/tool\n";
    let repo = Fixture::new(
        "component-links",
        &[
            (".kiln/pipeline.yaml", pipeline),
            (
                ".kiln/components/tool/component.yaml",
                "name: tool\nruns: job\nentrypoint: run\n",
            ),
            (".kiln/components/tool/bin/tool", "#!/bin/sh\n"),
            ("scripts/common.sh", "echo hi\n"),
        ],
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let tool = repo.dir.join(".kiln/components/tool/bin/tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::os::unix::fs::symlink("bin/tool", repo.dir.join(".kiln/components/tool/run")).unwrap();
    std::os::unix::fs::symlink(
        "../../../scripts/common.sh",
        repo.dir.join(".kiln/components/tool/common.sh"),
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
    assert_eq!(c.kind(".kiln/components/tool/run"), Some(FileKind::Link));
    assert_eq!(
        c.link(".kiln/components/tool/run").as_deref(),
        Some("bin/tool")
    );
    assert_eq!(
        kiln_pipeline::files::resolve(c, ".kiln/components/tool/common.sh").unwrap(),
        Some(("scripts/common.sh".into(), FileKind::File))
    );
    // The checker runs wasm, which can't run on a tokio thread.
    let c = c.clone();
    std::thread::spawn(move || {
        let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
        kiln_pipeline::compile_with_files(".kiln/pipeline.yaml", pipeline, &c, &mut checker)
            .unwrap_or_else(|d| panic!("{d}"));
    })
    .join()
    .unwrap();
}
