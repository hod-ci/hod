//! The caches through `RunnerService` (runner-protocol.md, section 8), with
//! the fake runner from `runners`: scopes per run, the first commit winning,
//! a fork pull request kept out of the default branch's scope, tag runs
//! without a cache, the checks on commits, and garbage collection. No Docker
//! needed; skipped when no Postgres is available.

use std::time::Duration;

use buffa::MessageField;
use connectrpc::ErrorCode;
use hod_forge::DiffBase;
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_server::cache::CacheSettings;
use hod_server::testing::{GitRepo, TestOptions, TestServer};
use hod_server::trigger::{self, Source, Started};
use sha2::{Digest, Sha256};

use crate::runners::{Runner, assigned};

const PIPELINE: &str = r#"version: 0
on: [push, pull_request]
jobs:
  build:
    steps: [{run: make}]
"#;

/// The repository's default branch (GitRepo's).
const MAIN: &str = "refs/heads/trunk";

struct Fixture {
    s: TestServer,
    repo: GitRepo,
    http: reqwest::Client,
}

impl Fixture {
    async fn new(name: &str) -> Option<Fixture> {
        Fixture::of(name, CacheSettings::default(), PIPELINE).await
    }

    async fn of(name: &str, cache: CacheSettings, pipeline: &str) -> Option<Fixture> {
        let s = TestServer::start_opts(TestOptions {
            cache,
            ..Default::default()
        })
        .await?;
        let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", pipeline)]);
        Some(Fixture {
            s,
            repo,
            http: hod_tls::client(),
        })
    }

    /// Starts a run for an event of `kind` on `git_ref` at HEAD.
    async fn start(&self, kind: &str, git_ref: &str, pr: Option<ir::PullRequest>) {
        let sha = self.repo.git(&["rev-parse", "HEAD"]);
        let event = ir::Event {
            r#type: kind.into(),
            sha,
            r#ref: git_ref.into(),
            pull_request: pr.map(MessageField::some).unwrap_or_default(),
            ..Default::default()
        };
        let repo = hod_server::trigger::resolve(
            &self.s.app,
            hod_server::trigger::Target::Url(&self.repo.url()),
        )
        .await
        .unwrap();
        let src = Source {
            repo,
            event,
            diff: DiffBase::None,
            peel_tag: false,
            origin: hod_server::trigger::Origin::Api,
            unless_sha: None,
            default_group: None,
            new_project_only: false,
            actor_user: None,
        };
        let started = trigger::start(&self.s.app, self.s.app.org, src)
            .await
            .unwrap();
        assert!(matches!(started, Started::Run(_)), "{started:?}");
    }

    async fn on_main(&self) {
        self.start("manual", "", None).await;
    }

    /// Uploads `body` as a cache blob for `a`.
    async fn upload(&self, r: &Runner, a: &rp::JobAssignment, body: &str) -> rp::Blob {
        let up = r
            .job(a)
            .prepare_upload(rp::PrepareUploadRequest {
                job_id: a.job_id.clone(),
                kind: rp::BlobKind::BLOB_KIND_CACHE.into(),
                size: body.len() as i64,
                sha256: hex::encode(Sha256::digest(body)),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let put = self
            .http
            .put(&up.url)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), 201);
        rp::Blob {
            key: up.key,
            size: body.len() as i64,
            sha256: hex::encode(Sha256::digest(body)),
            ..Default::default()
        }
    }

    async fn exists(&self, key: &str) -> bool {
        self.s.app.blobs.size(key).await.unwrap().is_some()
    }
}

fn key(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn family(n: u8) -> String {
    format!("f{n:01x}").repeat(32)
}

async fn commit(
    r: &Runner,
    a: &rp::JobAssignment,
    key: &str,
    blob: &rp::Blob,
) -> Result<bool, connectrpc::ConnectError> {
    commit_kind(r, a, key, blob, rp::CacheKind::CACHE_KIND_STEP, "").await
}

async fn commit_kind(
    r: &Runner,
    a: &rp::JobAssignment,
    key: &str,
    blob: &rp::Blob,
    kind: rp::CacheKind,
    family: &str,
) -> Result<bool, connectrpc::ConnectError> {
    r.job(a)
        .commit_cache(rp::CommitCacheRequest {
            job_id: a.job_id.clone(),
            key: key.into(),
            blob: MessageField::some(blob.clone()),
            kind: kind.into(),
            family: family.into(),
            ..Default::default()
        })
        .await
        .map(|r| r.into_owned().stored)
}

async fn lookup(
    r: &Runner,
    a: &rp::JobAssignment,
    key: &str,
) -> Result<Option<rp::CacheHit>, connectrpc::ConnectError> {
    lookup_kind(r, a, key, rp::CacheKind::CACHE_KIND_STEP, "").await
}

async fn lookup_kind(
    r: &Runner,
    a: &rp::JobAssignment,
    key: &str,
    kind: rp::CacheKind,
    family: &str,
) -> Result<Option<rp::CacheHit>, connectrpc::ConnectError> {
    r.job(a)
        .lookup_cache(rp::LookupCacheRequest {
            job_id: a.job_id.clone(),
            key: key.into(),
            kind: kind.into(),
            family: family.into(),
            ..Default::default()
        })
        .await
        .map(|r| r.into_owned().hit.into_option())
}

fn scopes(a: &rp::JobAssignment) -> (String, Vec<String>) {
    let c = a.cache.as_option().expect("cache access");
    (c.write_scope.clone(), c.read_scopes.clone())
}

#[tokio::test]
async fn an_entry_a_run_stores_is_restored_by_the_next() {
    let Some(f) = Fixture::new("cache-round-trip").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let a = r.take().await;
    assert_eq!(scopes(&a), (MAIN.into(), vec![MAIN.into()]));
    assert!(lookup(&r, &a, &key(1)).await.unwrap().is_none());
    let blob = f.upload(&r, &a, "outputs").await;
    assert!(commit(&r, &a, &key(1), &blob).await.unwrap());
    r.complete(&a, "success").await.unwrap();

    f.on_main().await;
    let b = r.take().await;
    let hit = lookup(&r, &b, &key(1)).await.unwrap().unwrap();
    assert!(hit.exact);
    assert_eq!(hit.scope, MAIN);
    let entry = hit.blob.as_option().unwrap();
    assert_eq!(
        (entry.key.as_str(), entry.sha256.as_str()),
        (blob.key.as_str(), blob.sha256.as_str())
    );
    let got = f.http.get(&entry.url).send().await.unwrap();
    assert_eq!(got.text().await.unwrap(), "outputs");

    // A dependency cache falls back on its family; a step entry never does.
    let dep = f.upload(&r, &b, "deps").await;
    let kind = rp::CacheKind::CACHE_KIND_DEPENDENCY;
    assert!(
        commit_kind(&r, &b, &key(2), &dep, kind, &family(1))
            .await
            .unwrap()
    );
    let near = lookup_kind(&r, &b, &key(3), kind, &family(1))
        .await
        .unwrap()
        .unwrap();
    assert!(!near.exact);
    assert_eq!(near.blob.as_option().unwrap().key, dep.key);
    assert!(
        lookup_kind(&r, &b, &key(3), kind, &family(2))
            .await
            .unwrap()
            .is_none()
    );
    assert!(lookup(&r, &b, &key(2)).await.unwrap().is_none());
}

#[tokio::test]
async fn two_runners_racing_on_one_key_store_one_entry() {
    let Some(f) = Fixture::new("cache-race").await else {
        return;
    };
    f.on_main().await;
    f.on_main().await;
    let r1 = Runner::register(&f.s, &["linux"]).await;
    let r2 = Runner::register(&f.s, &["linux"]).await;
    let a = r1.take().await;
    let b = r2.take().await;
    let blob_a = f.upload(&r1, &a, "from a").await;
    let blob_b = f.upload(&r2, &b, "from b").await;
    assert!(commit(&r1, &a, &key(1), &blob_a).await.unwrap());
    assert!(!commit(&r2, &b, &key(1), &blob_b).await.unwrap());
    // The loser's blob is gone; the winner's is what both read.
    assert!(f.exists(&blob_a.key).await);
    assert!(!f.exists(&blob_b.key).await);
    let hit = lookup(&r2, &b, &key(1)).await.unwrap().unwrap();
    assert_eq!(hit.blob.as_option().unwrap().key, blob_a.key);
}

#[tokio::test]
async fn a_fork_pull_request_never_writes_the_default_branchs_scope() {
    let Some(f) = Fixture::new("cache-fork").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let main = r.take().await;
    let shared = f.upload(&r, &main, "trusted").await;
    assert!(commit(&r, &main, &key(1), &shared).await.unwrap());
    r.complete(&main, "success").await.unwrap();

    // A pull request from a fork whose branch is called trunk too.
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    f.repo.git(&["update-ref", "refs/pull/7/head", &sha]);
    let pr = ir::PullRequest {
        number: 7,
        head_branch: "trunk".into(),
        base_branch: "trunk".into(),
        from_fork: true,
        ..Default::default()
    };
    f.start("pull_request", "refs/pull/7/head", Some(pr)).await;
    // Pull requests run on unprotected runners (KIL-198).
    let u = Runner::register_unprotected(&f.s, &["linux"]).await;
    let a = u.take().await;
    assert_eq!(
        scopes(&a),
        (
            "refs/pull/7".into(),
            vec!["refs/pull/7".into(), MAIN.into()]
        )
    );
    // It reads the default branch's entries...
    let hit = lookup(&u, &a, &key(1)).await.unwrap().unwrap();
    assert_eq!(hit.scope, MAIN);
    // ...but what it stores, even for a key the default branch will look
    // up, stays in its own scope.
    let planted = f.upload(&u, &a, "poison").await;
    assert!(commit(&u, &a, &key(2), &planted).await.unwrap());
    let err = commit(&u, &a, &key(1), &planted).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument); // one blob, one entry
    let planted = f.upload(&u, &a, "poison").await;
    assert!(commit(&u, &a, &key(1), &planted).await.unwrap());
    u.complete(&a, "success").await.unwrap();

    f.on_main().await;
    let b = r.take().await;
    assert!(lookup(&r, &b, &key(2)).await.unwrap().is_none());
    let hit = lookup(&r, &b, &key(1)).await.unwrap().unwrap();
    assert_eq!(hit.blob.as_option().unwrap().key, shared.key);
}

#[tokio::test]
async fn tag_runs_get_no_cache() {
    let Some(f) = Fixture::new("cache-tag").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let main = r.take().await;
    let blob = f.upload(&r, &main, "x").await;
    assert!(commit(&r, &main, &key(1), &blob).await.unwrap());
    r.complete(&main, "success").await.unwrap();

    f.repo.git(&["tag", "v1"]);
    f.start("manual", "refs/tags/v1", None).await;
    let a = r.take().await;
    assert!(a.cache.is_unset());
    let err = lookup(&r, &a, &key(1)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    let err = r
        .job(&a)
        .prepare_upload(rp::PrepareUploadRequest {
            job_id: a.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_CACHE.into(),
            size: 1,
            sha256: "0".repeat(64),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    let err = commit(&r, &a, &key(2), &blob).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument); // not its own upload either
}

#[tokio::test]
async fn jobs_holding_credentials_get_no_cache() {
    // `push:` is a credential outside pull requests; secrets and identity
    // count the same (hod_pipeline::holds_credentials).
    let pipeline = r#"version: 0
on: [push, pull_request]
jobs:
  build:
    steps: [{run: make}]
  release:
    steps: [{run: make release, push: [refs/tags/v*]}]
"#;
    let Some(f) = Fixture::of("cache-credentialed", CacheSettings::default(), pipeline).await
    else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let mut both = assigned(&r.sync(&[], 2).await);
    assert_eq!(both.len(), 2);
    let (a, b) = (both.remove(0), both.remove(0));
    let name = |a: &rp::JobAssignment| a.job.as_option().unwrap().name.clone();
    let (build, release) = if name(&a) == "build" { (a, b) } else { (b, a) };
    assert_eq!(name(&release), "release");
    assert_eq!(scopes(&build), (MAIN.into(), vec![MAIN.into()]));
    let blob = f.upload(&r, &build, "x").await;
    assert!(commit(&r, &build, &key(1), &blob).await.unwrap());

    // The release job restores nothing the build job wrote, and stores nothing.
    assert!(release.cache.is_unset());
    let err = lookup(&r, &release, &key(1)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    assert!(err.message.unwrap_or_default().contains("from scratch"));
    let err = r
        .job(&release)
        .prepare_upload(rp::PrepareUploadRequest {
            job_id: release.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_CACHE.into(),
            size: 1,
            sha256: "0".repeat(64),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
}

#[tokio::test]
async fn a_fresh_job_gets_no_cache() {
    let pipeline =
        "version: 0\non: [push]\njobs:\n  build:\n    fresh: true\n    steps: [{run: make}]\n";
    let Some(f) = Fixture::of("cache-fresh", CacheSettings::default(), pipeline).await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let a = r.take().await;
    assert!(a.cache.is_unset());
    let err = lookup(&r, &a, &key(1)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    assert!(err.message.unwrap_or_default().contains("fresh"));
}

#[tokio::test]
async fn commits_must_be_the_jobs_own_complete_uploads() {
    let Some(f) = Fixture::new("cache-checks").await else {
        return;
    };
    f.on_main().await;
    f.on_main().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let other = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let b = other.take().await;
    let theirs = f.upload(&other, &b, "theirs").await;
    let code = |e: connectrpc::ConnectError| e.code;

    // Another job's blob.
    assert_eq!(
        code(commit(&r, &a, &key(1), &theirs).await.unwrap_err()),
        ErrorCode::InvalidArgument
    );
    // A blob that was never uploaded.
    let up = r
        .job(&a)
        .prepare_upload(rp::PrepareUploadRequest {
            job_id: a.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_CACHE.into(),
            size: 3,
            sha256: "0".repeat(64),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let missing = rp::Blob {
        key: up.key,
        size: 3,
        sha256: "0".repeat(64),
        ..Default::default()
    };
    assert_eq!(
        code(commit(&r, &a, &key(1), &missing).await.unwrap_err()),
        ErrorCode::FailedPrecondition
    );
    // The wrong size.
    let mut mine = f.upload(&r, &a, "mine").await;
    mine.size += 1;
    assert_eq!(
        code(commit(&r, &a, &key(1), &mine).await.unwrap_err()),
        ErrorCode::InvalidArgument
    );
    mine.size -= 1;
    // Keys and families that aren't hex SHA-256, or the wrong kind's.
    assert_eq!(
        code(commit(&r, &a, "short", &mine).await.unwrap_err()),
        ErrorCode::InvalidArgument
    );
    let step = rp::CacheKind::CACHE_KIND_STEP;
    let dep = rp::CacheKind::CACHE_KIND_DEPENDENCY;
    assert_eq!(
        code(
            commit_kind(&r, &a, &key(1), &mine, step, &family(1))
                .await
                .unwrap_err()
        ),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        code(
            commit_kind(&r, &a, &key(1), &mine, dep, "")
                .await
                .unwrap_err()
        ),
        ErrorCode::InvalidArgument
    );
    // Another job, with this job's token.
    let theirs_job = rp::JobAssignment {
        job_id: b.job_id.clone(),
        ..a.clone()
    };
    assert_eq!(
        code(commit(&r, &theirs_job, &key(1), &mine).await.unwrap_err()),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        code(lookup(&r, &theirs_job, &key(1)).await.unwrap_err()),
        ErrorCode::PermissionDenied
    );
    // And then the real thing.
    assert!(commit(&r, &a, &key(1), &mine).await.unwrap());
}

#[tokio::test]
async fn garbage_collection_removes_unused_entries_and_orphaned_blobs() {
    // The server keeps its default grace: its own collector runs once at
    // start, and with no grace it could delete this test's uploads before
    // they are committed. Only the round below has none.
    let Some(f) = Fixture::new("cache-gc").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    f.on_main().await;
    let a = r.take().await;
    let kept = f.upload(&r, &a, "kept").await;
    let old = f.upload(&r, &a, "old").await;
    let orphan = f.upload(&r, &a, "orphan").await;
    assert!(commit(&r, &a, &key(1), &kept).await.unwrap());
    assert!(commit(&r, &a, &key(2), &old).await.unwrap());
    sqlx::query(
        "UPDATE cache_entries SET last_used_at = now() - interval '8 days' WHERE blob_key = $1",
    )
    .bind(&old.key)
    .execute(f.s.app.store.pool())
    .await
    .unwrap();

    let settings = CacheSettings {
        orphan_grace: Duration::ZERO,
        ..f.s.app.cache.clone()
    };
    let c = hod_server::cache::collect_once(&f.s.app, &settings)
        .await
        .unwrap();
    assert_eq!((c.entries, c.blobs), (1, 2));
    assert!(f.exists(&kept.key).await);
    assert!(!f.exists(&old.key).await);
    assert!(!f.exists(&orphan.key).await);
    assert!(lookup(&r, &a, &key(2)).await.unwrap().is_none());
    assert!(lookup(&r, &a, &key(1)).await.unwrap().is_some());
}
