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
