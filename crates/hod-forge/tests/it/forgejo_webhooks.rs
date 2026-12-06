//! Forgejo webhooks: signatures and conversion to `hod.v1.Event`. The
//! payloads here are cut down to what Hod reads; `recorded` checks the full
//! ones captured from a real Forgejo.

use hod_forge::{DiffBase, Forge, Forgejo, HeaderMap, Hook, WebhookError, forgejo_signature};
use serde_json::{Value, json};

const SECRET: &str = "s3cret-s3cret-s3cret-s3cret-s3cret";
const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";
const ZERO: &str = "0000000000000000000000000000000000000000";

fn forge() -> Forgejo {
    Forgejo::new("http://forge.test", "token", SECRET)
}

fn headers(event: &str, body: &[u8]) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("x-forgejo-event", event.parse().unwrap());
    h.insert("x-forgejo-delivery", "d-1".parse().unwrap());
    h.insert(
        "x-forgejo-signature",
        forgejo_signature(SECRET, body).parse().unwrap(),
    );
    h
}

fn parse(event: &str, payload: Value) -> Hook {
    let body = serde_json::to_vec(&payload).unwrap();
    let h = headers(event, &body);
    let f = forge();
    f.verify(&h, &body).unwrap();
    f.parse(&f.event_name(&h).unwrap(), &body).unwrap()
}

fn repo() -> Value {
    json!({
        "id": 1,
        "full_name": "hod/hod",
        "default_branch": "master",
        "clone_url": "http://forge.test/hod/hod.git"
    })
}

fn run(h: Hook) -> hod_forge::HookRun {
    match h {
        Hook::Run(r) => *r,
        Hook::Ignore(why) => panic!("ignored: {why}"),
        other => panic!("not a run: {other:?}"),
    }
}

fn ignored(h: Hook) -> String {
    match h {
        Hook::Ignore(why) => why,
        other => panic!("not ignored: {other:?}"),
    }
}

#[test]
fn signatures() {
    let f = forge();
    let body = br#"{"x":1}"#;
    let mut h = headers("push", body);
    assert_eq!(f.verify(&h, body), Ok(()));
    // Another body, another secret, a missing or empty or malformed header.
    assert!(matches!(
        f.verify(&h, br#"{"x":2}"#),
        Err(WebhookError::Signature(_))
    ));
    let other = Forgejo::new("http://forge.test", "token", "another-secret");
    assert!(matches!(
        other.verify(&h, body),
        Err(WebhookError::Signature(_))
    ));
    h.insert("x-forgejo-signature", "".parse().unwrap());
    assert!(matches!(
        f.verify(&h, body),
        Err(WebhookError::Signature(_))
    ));
    h.insert("x-forgejo-signature", "zz".parse().unwrap());
    assert!(matches!(
        f.verify(&h, body),
        Err(WebhookError::Signature(_))
    ));
    // The right signature, cut short.
    let short = &forgejo_signature(SECRET, body)[..32];
    h.insert("x-forgejo-signature", short.parse().unwrap());
    assert!(matches!(
        f.verify(&h, body),
        Err(WebhookError::Signature(_))
    ));
    h.remove("x-forgejo-signature");
    assert!(matches!(
        f.verify(&h, body),
        Err(WebhookError::Signature(_))
    ));
    // Gitea's header name works too.
    h.insert(
        "x-gitea-signature",
        forgejo_signature(SECRET, body).parse().unwrap(),
    );
    assert_eq!(f.verify(&h, body), Ok(()));
}

#[test]
fn delivery_ids() {
    let f = forge();
    let mut h = headers("push", b"{}");
    assert_eq!(f.delivery_id(&h).unwrap(), "d-1");
    h.remove("x-forgejo-delivery");
    assert!(f.delivery_id(&h).is_err());
}

#[test]
fn a_push_to_a_branch() {
    let r = run(parse(
        "push",
        json!({
            "ref": "refs/heads/main",
            "before": A,
            "after": B,
            "commits": [{"id": B, "message": "second\n"}, {"id": A, "message": "first\n"}],
            "total_commits": 2,
            "repository": repo(),
            "pusher": {"login": "itay"},
            "sender": {"login": "someone"}
        }),
    ));
    assert_eq!(r.diff, DiffBase::Before(A.into()));
    assert!(!r.peel_tag);
    assert_eq!(r.repo.clone_url, "http://forge.test/hod/hod.git");
    insta::assert_json_snapshot!(r.event, @r#"
    {
      "type": "push",
      "ref": "refs/heads/main",
      "sha": "2222222222222222222222222222222222222222",
      "beforeSha": "1111111111111111111111111111111111111111",
      "branch": "main",
      "commitMessages": [
        "first\n",
        "second\n"
      ],
      "repository": {
        "fullName": "hod/hod",
        "defaultBranch": "master",
        "forge": "forgejo"
      },
      "actor": {
        "login": "itay"
      }
    }
    "#);
}

#[test]
fn a_new_branch_and_a_deleted_one() {
    let mut p = json!({
        "ref": "refs/heads/feature",
        "before": ZERO,
        "after": B,
        "commits": [],
        "repository": repo(),
    });
    let r = run(parse("push", p.clone()));
    assert_eq!(r.diff, DiffBase::NewBranch);
    assert_eq!(r.event.before_sha, "");

    p["before"] = A.into();
    p["after"] = ZERO.into();
    assert_eq!(ignored(parse("push", p)), "refs/heads/feature was deleted");
}

#[test]
fn a_tag() {
    let r = run(parse(
        "push",
        json!({"ref": "refs/tags/v1.2.0", "before": ZERO, "after": B, "repository": repo()}),
    ));
    assert_eq!(
        (r.event.r#type.as_str(), r.event.tag.as_str()),
        ("tag", "v1.2.0")
    );
    assert_eq!(r.event.branch, "");
    assert_eq!(r.diff, DiffBase::None);
    assert!(r.peel_tag);
}

fn pull_request(action: &str, head_repo: i64) -> Value {
    json!({
        "action": action,
        "number": 7,
        "pull_request": {
            "number": 7,
            "title": "Add a thing",
            "draft": true,
            "labels": [{"name": "ci"}],
            "base": {"ref": "master", "sha": A, "repo_id": 1},
            "head": {"ref": "thing", "sha": B, "repo_id": head_repo},
            "merge_base": A
        },
        "repository": repo(),
        "sender": {"login": "itay"}
    })
}

#[test]
fn pull_requests() {
    for action in ["opened", "synchronized", "reopened"] {
        let r = run(parse("pull_request", pull_request(action, 1)));
        assert_eq!(r.diff, DiffBase::MergeBase(A.into()), "{action}");
        assert_eq!(r.event.sha, B);
    }
    let r = run(parse("pull_request", pull_request("opened", 1)));
    insta::assert_json_snapshot!(r.event, @r#"
    {
      "type": "pull_request",
      "ref": "refs/pull/7/head",
      "sha": "2222222222222222222222222222222222222222",
      "repository": {
        "fullName": "hod/hod",
        "defaultBranch": "master",
        "forge": "forgejo"
      },
      "actor": {
        "login": "itay"
      },
      "pullRequest": {
        "number": "7",
        "title": "Add a thing",
        "baseBranch": "master",
        "headBranch": "thing",
        "draft": true,
        "labels": [
          "ci"
        ]
      }
    }
    "#);
    for action in ["closed", "edited", "label_updated", "reviewed"] {
        let why = ignored(parse("pull_request", pull_request(action, 1)));
        assert!(why.contains(action), "{why}");
    }
    let why = ignored(parse("pull_request", pull_request("opened", 2)));
    assert!(why.contains("forks"), "{why}");
}

#[test]
fn other_events_and_bad_payloads() {
    assert_eq!(
        ignored(parse("issues", json!({}))),
        "issues events don't start runs"
    );
    let f = forge();
    assert!(matches!(
        f.parse("push", b"{"),
        Err(WebhookError::Invalid(_))
    ));
    assert!(matches!(
        f.parse("pull_request", b"{}"),
        Err(WebhookError::Invalid(_))
    ));
    let mut h = headers("push", b"{}");
    h.remove("x-forgejo-event");
    assert!(matches!(f.event_name(&h), Err(WebhookError::Invalid(_))));
}
