//! Minting OIDC tokens for steps (design/secrets.md, phase S6), with
//! the fake runner: a step gets a token for each grant, signed by the org's
//! issuer, with an exact `sub`; other steps, other names, ended leases and
//! forks get none, and every token is recorded. Skipped when no Postgres is
//! available.

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use connectrpc::ErrorCode;
use hod_api::{JobResult, ReasonCode};
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use serde_json::Value;

use crate::runners::Runner;
use crate::secret_release::{Fixture, MAIN, wait_ended};

const DEPLOY: &str = r#"version: 0
on: [push, pull_request]
jobs:
  deploy:
    steps:
      - run: npm ci
      - run: aws s3 cp x s3://y
        identity: {audience: sts.amazonaws.com}
      - run: vault login
        identity: [{name: vault, audience: hod-vault}]
"#;

fn mint(a: &rp::JobAssignment, step: u32, name: &str) -> rp::MintIdentityRequest {
    rp::MintIdentityRequest {
        job_id: a.job_id.clone(),
        step,
        name: name.into(),
        ..Default::default()
    }
}

/// The token's claims, once its signature checks out against the issuer's
/// published keys.
async fn verified(f: &Fixture, token: &str) -> Value {
    let issuer = f.s.app.oidc.as_ref().unwrap();
    let jwks = issuer.jwks().await.unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    let key = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kid"] == header["kid"])
        .unwrap();
    let b = |m: &str| URL_SAFE_NO_PAD.decode(key[m].as_str().unwrap()).unwrap();
    RsaPublicKeyComponents {
        n: b("n"),
        e: b("e"),
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        format!("{}.{}", parts[0], parts[1]).as_bytes(),
        &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
    )
    .unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap()
}

#[tokio::test]
async fn a_step_gets_a_token_for_each_grant_and_nothing_else() {
    let Some(f) = Fixture::new("identity-mint", DEPLOY).await else {
        return;
    };
    let run = f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    assert!(
        a.secrets.is_empty(),
        "tokens don't travel in the assignment"
    );
    let job = r.job(&a);

    let got = job.mint_identity(mint(&a, 1, "token")).await.unwrap();
    let got = got.into_owned();
    let c = verified(&f, &got.token).await;
    let (org, project) = (f.s.app.org, f.project);
    let iss = format!("{}/oidc/{org}", f.s.url);
    assert_eq!(c["iss"], iss);
    assert_eq!(
        c["sub"],
        format!("org:acme@{org}:project:app@{project}:ref:{MAIN}")
    );
    assert_eq!(c["aud"], "sts.amazonaws.com");
    assert_eq!(c["exp"].as_i64().unwrap() - c["iat"].as_i64().unwrap(), 300);
    assert!(c["nbf"].as_i64().unwrap() < c["iat"].as_i64().unwrap());
    assert_eq!(got.expires_in_ms, 300_000);
    assert_eq!(c["org"], "acme");
    assert_eq!(c["project"], "app");
    assert_eq!(c["project_id"], project.to_string());
    assert_eq!(c["ref"], MAIN);
    assert_eq!(c["ref_type"], "branch");
    assert_eq!(c["event"], "push");
    assert_eq!(c["run_id"], run.to_string());
    assert_eq!(c["run_number"], 1);
    assert_eq!(c["run_attempt"], 1);
    assert_eq!(c["job"], "deploy");
    assert_eq!(c["job_attempt"], 1);
    assert_eq!(c["step"], 2);
    assert!(c.get("azp").is_none(), "AWS would check azp instead of aud");

    let vault = job.mint_identity(mint(&a, 2, "vault")).await.unwrap();
    let c = verified(&f, &vault.into_owned().token).await;
    assert_eq!(c["aud"], "hod-vault");
    assert_eq!(c["step"], 3);

    // Steps and names that aren't granted, and steps that don't exist.
    for (step, name, code) in [
        (0, "token", ErrorCode::PermissionDenied),
        (2, "token", ErrorCode::PermissionDenied),
        (1, "vault", ErrorCode::PermissionDenied),
        (9, "token", ErrorCode::InvalidArgument),
    ] {
        let err = job.mint_identity(mint(&a, step, name)).await.unwrap_err();
        assert_eq!(err.code, code, "step {step} {name}: {err:?}");
    }
    // The runner's own access token isn't a job token.
    let err = r.c.mint_identity(mint(&a, 1, "token")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);

    let releases =
        f.s.app
            .store
            .identity_releases(org, a.job_id.parse().unwrap())
            .await
            .unwrap();
    let rows: Vec<_> = releases
        .iter()
        .map(|r| (r.step, r.name.as_str(), r.audience.as_str(), r.attempt))
        .collect();
    assert_eq!(
        rows,
        [
            (1, "token", "sts.amazonaws.com", 1),
            (2, "vault", "hod-vault", 1)
        ]
    );

    // Once the job ends, its token mints nothing.
    r.complete(&a, "success").await.unwrap();
    let err = job.mint_identity(mint(&a, 1, "token")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated, "{err:?}");
}

#[tokio::test]
async fn a_forks_run_gets_no_identity() {
    let Some(f) = Fixture::new("identity-fork", DEPLOY).await else {
        return;
    };
    let pr = ir::PullRequest {
        number: 7,
        from_fork: true,
        ..Default::default()
    };
    let run = f.start("pull_request", "refs/pull/7/head", Some(pr)).await;
    let r = Runner::register_unprotected(&f.s, &[]).await;
    let (result, code, reason) = wait_ended(&f, &r, run, "deploy").await;
    assert_eq!(
        (result, code),
        (Some(JobResult::Failure), Some(ReasonCode::Secret))
    );
    assert!(
        reason.contains("runs from forks get no OIDC identity")
            && reason.contains("step 2 (aws s3 cp x s3://y) is granted identity"),
        "{reason}"
    );
}

#[tokio::test]
async fn a_step_that_wont_run_needs_no_identity() {
    let pipeline = r#"version: 0
on: [pull_request]
jobs:
  test:
    steps:
      - run: test
      - run: deploy
        if: "!has(event.pull_request)"
        identity: {audience: x}
"#;
    let Some(f) = Fixture::new("identity-skipped", pipeline).await else {
        return;
    };
    let pr = ir::PullRequest {
        number: 7,
        from_fork: true,
        ..Default::default()
    };
    f.start("pull_request", "refs/pull/7/head", Some(pr)).await;
    let r = Runner::register_unprotected(&f.s, &[]).await;
    let a = r.take().await;
    assert_eq!(a.job.as_option().map(|j| j.name.as_str()), Some("test"));
}

#[tokio::test]
async fn a_step_whose_if_is_false_gets_no_token() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  deploy:
    steps:
      - run: test
        identity: {audience: x}
      - run: deploy
        if: event.ref == "refs/heads/release"
        identity: {audience: sts.amazonaws.com}
"#;
    let Some(f) = Fixture::new("identity-if", pipeline).await else {
        return;
    };
    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    let job = r.job(&a);
    job.mint_identity(mint(&a, 0, "token")).await.unwrap();
    let err = job.mint_identity(mint(&a, 1, "token")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied, "{err:?}");
    assert!(
        err.message
            .as_deref()
            .unwrap_or("")
            .contains("doesn't run in this run"),
        "{err:?}"
    );
    // A huge step index is an error, not a panic.
    let err = job
        .mint_identity(mint(&a, u32::MAX, "token"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument, "{err:?}");
}
