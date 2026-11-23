//! The payloads a real Forgejo sent (recorded by `just
//! record-forgejo-fixtures` into tests/fixtures/forgejo/) and GitHub's
//! examples (tests/fixtures/github/README.md), converted. This is what checks
//! the event schema against real payloads (pipeline-format.md, open
//! question 1).

use std::fmt::Write;
use std::path::PathBuf;

use kiln_forge::{DiffBase, Forge, Forgejo, GitHub, GitHubApp, Hook, RerunTarget};

fn fixtures(forge: &str) -> Vec<(String, String, Vec<u8>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(forge);
    let mut out: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| {
            let path = e.unwrap().path();
            let name = path
                .file_name()?
                .to_str()?
                .strip_suffix(".json")?
                .to_string();
            let event = std::fs::read_to_string(path.with_extension("event")).unwrap();
            Some((
                name,
                event.trim().to_string(),
                std::fs::read(&path).unwrap(),
            ))
        })
        .collect();
    out.sort();
    out
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// One line per payload: what Kiln makes of it.
fn summary(name: &str, hook: &Hook) -> String {
    match hook {
        Hook::Ignore(why) => format!("{name}: ignored: {why}"),
        Hook::Rerun(r) => match &r.target {
            RerunTarget::Job { run, job } => {
                format!("{name}: rerun {} job {job} of run {run}", r.repo)
            }
            RerunTarget::Commit { sha } => {
                format!("{name}: rerun {} failed jobs @{}", r.repo, short(sha))
            }
        },
        Hook::Run(r) => {
            let e = &r.event;
            let mut s = format!("{name}: {} {} @{}", e.r#type, e.r#ref, short(&e.sha));
            if !e.branch.is_empty() {
                write!(s, " branch={}", e.branch).unwrap();
            }
            if !e.tag.is_empty() {
                write!(s, " tag={}", e.tag).unwrap();
            }
            if let Some(pr) = e.pull_request.as_option() {
                write!(
                    s,
                    " pr=#{} {}<-{} fork={} draft={}",
                    pr.number, pr.base_branch, pr.head_branch, pr.from_fork, pr.draft
                )
                .unwrap();
            }
            let diff = match &r.diff {
                DiffBase::Before(b) => format!("before {}", short(b)),
                DiffBase::NewBranch => "default branch".into(),
                DiffBase::MergeBase(b) => format!("merge base {}", short(b)),
                DiffBase::None => "none".into(),
            };
            write!(s, " diff={diff}").unwrap();
            if r.peel_tag {
                s.push_str(" peel");
            }
            if !e.commit_messages.is_empty() {
                let m: Vec<&str> = e.commit_messages.iter().map(|m| m.trim()).collect();
                write!(s, " messages={m:?}").unwrap();
            }
            let repo = e.repository.as_option().unwrap();
            write!(
                s,
                " repo={}({}, {}) actor={}",
                repo.full_name,
                repo.default_branch,
                repo.forge,
                e.actor.as_option().map_or("", |a| a.login.as_str())
            )
            .unwrap();
            s
        }
    }
}

#[test]
fn recorded_payloads() {
    let f = Forgejo::new("http://127.0.0.1", "token", "secret");
    let mut lines = Vec::new();
    for (name, event, body) in fixtures("forgejo") {
        let hook = f
            .parse(&event, &body)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Hook::Run(r) = &hook {
            assert!(
                r.clone_url.ends_with("/kiln/app.git"),
                "{name}: {}",
                r.clone_url
            );
            assert_eq!(r.event.sha.len(), 40, "{name}");
        }
        lines.push(summary(&name, &hook));
    }
    assert_eq!(lines.len(), 11, "every recorded payload: {lines:#?}");
    let text = lines.join("\n");
    // Oldest commit first, though Forgejo sends the newest first.
    assert!(
        text.contains(r#"messages=["first change", "second change"]"#),
        "{text}"
    );
    insta::assert_snapshot!(text, @r#"
    pull-request-closed: ignored: pull request action "closed" doesn't start runs
    pull-request-from-fork: ignored: pull requests from forks don't run yet: they need approval, which Kiln doesn't have
    pull-request-opened: pull_request refs/pull/1/head @17c05f5 pr=#1 trunk<-change fork=false draft=false diff=merge base f857554 repo=kiln/app(trunk, forgejo) actor=kiln
    pull-request-synchronized: pull_request refs/pull/1/head @fa3fb26 pr=#1 trunk<-change fork=false draft=false diff=merge base f857554 repo=kiln/app(trunk, forgejo) actor=kiln
    push: push refs/heads/trunk @f857554 branch=trunk diff=before d8cb494 messages=["first change", "second change"] repo=kiln/app(trunk, forgejo) actor=kiln
    push-annotated-tag: tag refs/tags/v1.0.0 @d624f67 tag=v1.0.0 diff=none peel repo=kiln/app(trunk, forgejo) actor=kiln
    push-branch-for-pr: push refs/heads/change @17c05f5 branch=change diff=default branch messages=["commit"] repo=kiln/app(trunk, forgejo) actor=kiln
    push-branch-not-in-on: push refs/heads/docs @f857554 branch=docs diff=default branch repo=kiln/app(trunk, forgejo) actor=kiln
    push-branch-with-pr: push refs/heads/change @fa3fb26 branch=change diff=before 17c05f5 messages=["commit"] repo=kiln/app(trunk, forgejo) actor=kiln
    push-new-branch: push refs/heads/feature/fail @d1fcfd0 branch=feature/fail diff=default branch messages=["commit"] repo=kiln/app(trunk, forgejo) actor=kiln
    push-new-default-branch: push refs/heads/trunk @d8cb494 branch=trunk diff=default branch messages=["commit"] repo=kiln/app(trunk, forgejo) actor=kiln
    "#);
}

/// A GitHub with the test App (tests/fixtures/github/README.md).
pub fn test_github(api: &str) -> GitHub {
    let key = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github/test-app-key.pem"),
    )
    .unwrap();
    GitHub::new(&GitHubApp {
        app_id: "1".into(),
        client_id: "Iv1.test".into(),
        private_key: key.into(),
        webhook_secret: "secret".into(),
        url: "https://github.com".into(),
    })
    .unwrap()
    .with_api_url(api)
}

#[test]
fn github_example_payloads() {
    let f = test_github("http://127.0.0.1:1");
    let mut lines = Vec::new();
    for (name, event, body) in fixtures("github") {
        let hook = f
            .parse(&event, &body)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Hook::Run(r) = &hook {
            assert!(
                f.repo_for_url(&r.clone_url).is_some(),
                "{name}: {}",
                r.clone_url
            );
            assert_eq!(r.event.sha.len(), 40, "{name}");
        }
        lines.push(summary(&name, &hook));
    }
    assert_eq!(lines.len(), 14, "every example payload: {lines:#?}");
    insta::assert_snapshot!(lines.join("\n"), @r#"
    check-run-completed: ignored: check run action "completed" needs nothing from Kiln
    check-run-rerequested: ignored: check run "randscape" isn't one of Kiln's jobs
    check-suite-requested: ignored: check suite action "requested" needs nothing from Kiln
    check-suite-rerequested: rerun Codertocat/Hello-World failed jobs @ec26c3e
    installation-created: ignored: installation events need nothing from Kiln: it finds installations when it needs them
    ping: ignored: ping: the webhook reaches Kiln
    pull-request-closed: ignored: pull request action "closed" doesn't start runs
    pull-request-labeled: ignored: pull request action "labeled" doesn't start runs
    pull-request-opened: pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    pull-request-reopened: pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    pull-request-synchronize: pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    push: ignored: refs/tags/simple-tag was deleted
    push-new-branch: push refs/heads/master @6113728 branch=master diff=default branch messages=["Initial commit"] repo=Codertocat/Hello-World(master, github) actor=Codertocat
    push-with-installation: ignored: refs/tags/simple-tag was deleted
    "#);
}
