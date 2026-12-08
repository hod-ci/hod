//! The payloads a real Forgejo and a real GitLab sent (recorded by `just
//! record-forgejo-fixtures` and `just record-gitlab-fixtures` into
//! tests/fixtures/<forge>/) and GitHub's
//! examples (tests/fixtures/github/README.md), converted. This is what checks
//! the event schema against real payloads (pipeline-format.md, open
//! question 1).

use std::fmt::Write;
use std::path::PathBuf;

use hod_forge::{DiffBase, Forge, Forgejo, GitHub, GitHubApp, GitLab, Hook, RerunTarget};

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

/// One line per payload: what Hod makes of it.
fn summary(name: &str, hook: &Hook) -> String {
    match hook {
        Hook::Ignore(why) => format!("{name}: ignored: {why}"),
        Hook::Discard(why) => format!("{name}: discarded: {why}"),
        Hook::Repositories(r) => {
            let names = |v: &[hod_forge::RepoId]| {
                v.iter()
                    .map(|r| format!("{}#{}", r.name, r.id))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            format!(
                "{name}: repositories {:?} on {} ({:?}) added=[{}] removed=[{}]",
                r.action,
                r.account,
                r.selection,
                names(&r.added),
                names(&r.removed)
            )
        }
        Hook::Rerun(r) => match &r.target {
            RerunTarget::Job { run, job } => {
                format!(
                    "{name}: rerun {}#{} job {job} of run {run}",
                    r.repo.name, r.repo.id
                )
            }
            RerunTarget::Commit { sha } => {
                format!(
                    "{name}: rerun {}#{} failed jobs @{}",
                    r.repo.name,
                    r.repo.id,
                    short(sha)
                )
            }
        },
        Hook::Run(r) => {
            let e = &r.event;
            let mut s = format!(
                "{name}: {}#{} {} {} @{}",
                r.repo.name,
                r.repo.id,
                e.r#type,
                e.r#ref,
                short(&e.sha)
            );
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
                DiffBase::Branch(b) => format!("branch {b}"),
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
                r.repo.clone_url.ends_with("/hod/app.git"),
                "{name}: {}",
                r.repo.clone_url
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
    pull-request-from-fork: ignored: pull requests from forks don't run yet: they need approval, which Hod doesn't have
    pull-request-opened: hod/app#1 pull_request refs/pull/1/head @17c05f5 pr=#1 trunk<-change fork=false draft=false diff=merge base f857554 repo=hod/app(trunk, forgejo) actor=hod
    pull-request-synchronized: hod/app#1 pull_request refs/pull/1/head @fa3fb26 pr=#1 trunk<-change fork=false draft=false diff=merge base f857554 repo=hod/app(trunk, forgejo) actor=hod
    push: hod/app#1 push refs/heads/trunk @f857554 branch=trunk diff=before d8cb494 messages=["first change", "second change"] repo=hod/app(trunk, forgejo) actor=hod
    push-annotated-tag: hod/app#1 tag refs/tags/v1.0.0 @d624f67 tag=v1.0.0 diff=none peel repo=hod/app(trunk, forgejo) actor=hod
    push-branch-for-pr: hod/app#1 push refs/heads/change @17c05f5 branch=change diff=default branch messages=["commit"] repo=hod/app(trunk, forgejo) actor=hod
    push-branch-not-in-on: hod/app#1 push refs/heads/docs @f857554 branch=docs diff=default branch repo=hod/app(trunk, forgejo) actor=hod
    push-branch-with-pr: hod/app#1 push refs/heads/change @fa3fb26 branch=change diff=before 17c05f5 messages=["commit"] repo=hod/app(trunk, forgejo) actor=hod
    push-new-branch: hod/app#1 push refs/heads/feature/fail @d1fcfd0 branch=feature/fail diff=default branch messages=["commit"] repo=hod/app(trunk, forgejo) actor=hod
    push-new-default-branch: hod/app#1 push refs/heads/trunk @d8cb494 branch=trunk diff=default branch messages=["commit"] repo=hod/app(trunk, forgejo) actor=hod
    "#);
}

/// A GitHub with the test App (tests/fixtures/github/README.md).
pub fn test_github(api: &str) -> GitHub {
    let key = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github/test-app-key.pem"),
    )
    .unwrap();
    GitHub::new(&GitHubApp {
        client_secret: None,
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
                f.repo_for_url(&r.repo.clone_url).is_some(),
                "{name}: {}",
                r.repo.clone_url
            );
            assert_eq!(r.event.sha.len(), 40, "{name}");
        }
        lines.push(summary(&name, &hook));
    }
    assert_eq!(lines.len(), 21, "every example payload: {lines:#?}");
    insta::assert_snapshot!(lines.join("\n"), @r#"
    check-run-completed: discarded: check run action "completed" needs nothing from Hod
    check-run-rerequested: ignored: check run "randscape" isn't one of Hod's jobs
    check-suite-requested: discarded: check suite action "requested" needs nothing from Hod
    check-suite-rerequested: rerun Codertocat/Hello-World#186853002 failed jobs @ec26c3e
    installation-created: repositories Installed on Codertocat (Selected) added=[Codertocat/Hello-World#186853002] removed=[]
    installation-deleted: repositories Uninstalled on octocat (Selected) added=[] removed=[octocat/Hello-World#1296269]
    installation-new-permissions-accepted: ignored: installation new_permissions_accepted: the App's new permissions need nothing from Hod
    installation-repositories-added: repositories Changed on Codertocat (Selected) added=[Codertocat/Space#186853007] removed=[]
    installation-repositories-all-to-selected: repositories Changed on octocat (Selected) added=[] removed=[]
    installation-repositories-removed: repositories Changed on octocat (Selected) added=[] removed=[octocat/Hello-World#1296269]
    installation-suspend: repositories Suspended on Codertocat (All) added=[] removed=[]
    installation-unsuspend: repositories Unsuspended on Codertocat (All) added=[] removed=[]
    ping: ignored: ping: the webhook reaches Hod
    pull-request-closed: ignored: pull request action "closed" doesn't start runs
    pull-request-labeled: ignored: pull request action "labeled" doesn't start runs
    pull-request-opened: Codertocat/Hello-World#186853002 pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    pull-request-reopened: Codertocat/Hello-World#186853002 pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    pull-request-synchronize: Codertocat/Hello-World#186853002 pull_request refs/pull/2/head @ec26c3e pr=#2 master<-changes fork=false draft=false diff=before f95f852 repo=Codertocat/Hello-World(master, github) actor=Codertocat
    push: ignored: refs/tags/simple-tag was deleted
    push-new-branch: Codertocat/Hello-World#186853002 push refs/heads/master @6113728 branch=master diff=default branch messages=["Initial commit"] repo=Codertocat/Hello-World(master, github) actor=Codertocat
    push-with-installation: ignored: refs/tags/simple-tag was deleted
    "#);
}

#[test]
fn recorded_gitlab_payloads() {
    let f = GitLab::new("http://127.0.0.1:54332", "token", Some("secret"), None).unwrap();
    let mut lines = Vec::new();
    let mut fixtures = fixtures("gitlab");
    // An update that changed no code, made from the recorded one: GitLab
    // sends those when it rechecks a merge request, when it likes.
    let (_, event, body) = fixtures
        .iter()
        .find(|(n, _, _)| n == "merge-request-updated")
        .unwrap()
        .clone();
    let mut no_code: serde_json::Value = serde_json::from_slice(&body).unwrap();
    no_code["object_attributes"]
        .as_object_mut()
        .unwrap()
        .remove("oldrev");
    fixtures.push((
        "merge-request-updated-no-code".into(),
        event,
        serde_json::to_vec(&no_code).unwrap(),
    ));
    for (name, event, body) in fixtures {
        let hook = f
            .parse(&event, &body)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Hook::Run(r) = &hook {
            assert!(
                f.repo_for_url(&r.repo.clone_url).is_some(),
                "{name}: {}",
                r.repo.clone_url
            );
            assert_eq!(r.event.sha.len(), 40, "{name}");
        }
        // The test users' names end in an ID of their own.
        let line = summary(&name, &hook);
        let line = hide_user_ids(&line);
        lines.push(line);
    }
    assert_eq!(lines.len(), 13, "every recorded payload: {lines:#?}");
    let text = lines.join("\n");
    // GitLab lists the oldest commit first.
    assert!(
        text.contains(r#"messages=["first change", "second change"]"#),
        "{text}"
    );
    insta::assert_snapshot!(text, @r#"
    merge-request-closed: ignored: merge request action "close" doesn't start runs
    merge-request-from-fork: ignored: merge requests from forks don't run yet: they need approval, which Hod doesn't have
    merge-request-opened: hod-[ID]/app#26 pull_request refs/merge-requests/1/head @435cb88 pr=#1 trunk<-change fork=false draft=false diff=branch trunk repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    merge-request-updated: hod-[ID]/app#26 pull_request refs/merge-requests/1/head @fa066bd pr=#1 trunk<-change fork=false draft=false diff=branch trunk repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push: hod-[ID]/app#27 push refs/heads/trunk @f3148f7 branch=trunk diff=before 65e5ffe messages=["first change", "second change"] repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push-branch-deleted: ignored: refs/heads/docs was deleted
    push-branch-for-mr: hod-[ID]/app#26 push refs/heads/change @435cb88 branch=change diff=default branch messages=["commit"] repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push-branch-not-in-on: hod-[ID]/app#27 push refs/heads/docs @f3148f7 branch=docs diff=default branch repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push-branch-with-mr: hod-[ID]/app#26 push refs/heads/change @fa066bd branch=change diff=before 435cb88 messages=["commit"] repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push-new-branch: hod-[ID]/app#27 push refs/heads/feature/fail @2aadaef branch=feature/fail diff=default branch messages=["commit"] repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    push-new-default-branch: hod-[ID]/app#27 push refs/heads/trunk @65e5ffe branch=trunk diff=default branch messages=["commit"] repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    tag-push-annotated: hod-[ID]/app#27 tag refs/tags/v1.0.0 @dc3816c tag=v1.0.0 diff=none peel repo=hod-[ID]/app(trunk, gitlab) actor=hod-[ID]
    merge-request-updated-no-code: ignored: an update without new commits doesn't start runs
    "#);
}

/// `hod-1a2b3c4d` and `other-1a2b3c4d` (the test users) as `hod-[ID]`.
fn hide_user_ids(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(['h', 'o']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let prefix = ["hod-", "other-"].into_iter().find(|p| rest.starts_with(p));
        match prefix {
            Some(p)
                if rest.len() >= p.len() + 8
                    && rest[p.len()..p.len() + 8]
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit()) =>
            {
                out.push_str(p);
                out.push_str("[ID]");
                rest = &rest[p.len() + 8..];
            }
            _ => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
