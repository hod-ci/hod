//! Property tests of webhook parsing (docs/design/testing.md, section 3):
//! payloads are untrusted, so whatever JSON arrives, every forge's parser
//! returns a hook or an error, never a panic. Fuzzing (fuzz/) goes further,
//! on raw bytes.

use kiln_forge::{Forge, Forgejo, GitLab};
use proptest::prelude::*;
use serde_json::{Value, json};

/// JSON with the keys the parsers look at, holding anything.
fn payload() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        "[a-z0-9/._-]{0,12}".prop_map(Value::from),
        Just(Value::from("0000000000000000000000000000000000000000")),
        Just(Value::from("refs/heads/main")),
        Just(Value::from("refs/tags/v1.0.0")),
    ];
    let keys = prop_oneof![
        Just("ref"),
        Just("before"),
        Just("after"),
        Just("commits"),
        Just("message"),
        Just("repository"),
        Just("project"),
        Just("full_name"),
        Just("clone_url"),
        Just("git_http_url"),
        Just("path_with_namespace"),
        Just("default_branch"),
        Just("pull_request"),
        Just("object_attributes"),
        Just("action"),
        Just("number"),
        Just("iid"),
        Just("head"),
        Just("base"),
        Just("sha"),
        Just("repo_id"),
        Just("source_project_id"),
        Just("target_project_id"),
        Just("last_commit"),
        Just("id"),
        Just("labels"),
        Just("oldrev"),
        Just("user"),
        Just("sender"),
        Just("installation"),
        Just("check_run"),
        Just("check_suite"),
        Just("draft"),
    ];
    leaf.prop_recursive(4, 48, 8, move |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(keys.clone(), inner, 0..8).prop_map(|m| {
                Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
            }),
        ]
    })
}

fn forges() -> Vec<(Box<dyn Forge>, &'static [&'static str])> {
    vec![
        (
            Box::new(Forgejo::new("http://127.0.0.1", "t", "secret")),
            &["push", "pull_request", "create"],
        ),
        (
            Box::new(
                GitLab::new(
                    "http://127.0.0.1",
                    "t",
                    Some("a-secret-token-of-32-characters!!"),
                    None,
                )
                .unwrap(),
            ),
            &["push", "tag_push", "merge_request", "note"],
        ),
        (
            Box::new(crate::recorded::test_github("http://127.0.0.1:1")),
            &[
                "push",
                "pull_request",
                "check_run",
                "check_suite",
                "installation",
                "ping",
            ],
        ),
    ]
}

proptest! {
    #[test]
    fn parsing_never_panics(body in payload()) {
        let bytes = serde_json::to_vec(&body).unwrap();
        for (forge, events) in forges() {
            for event in events {
                let _ = forge.parse(event, &bytes);
            }
        }
    }

    /// Recorded payloads with one field replaced by something else.
    #[test]
    fn mangled_real_payloads_never_panic(field in 0usize..64, value in payload()) {
        let real = [
            include_str!("../fixtures/gitlab/merge-request-opened.json"),
            include_str!("../fixtures/gitlab/push.json"),
            include_str!("../fixtures/forgejo/pull-request-opened.json"),
            include_str!("../fixtures/forgejo/push.json"),
        ];
        for text in real {
            let mut v: Value = serde_json::from_str(text).unwrap();
            mangle(&mut v, field, &value);
            let bytes = serde_json::to_vec(&v).unwrap();
            for (forge, events) in forges() {
                for event in events {
                    let _ = forge.parse(event, &bytes);
                }
            }
        }
    }
}

/// Replaces the `n`th value in `v` (depth first) with `with`.
fn mangle(v: &mut Value, n: usize, with: &Value) {
    fn walk(v: &mut Value, n: &mut usize, with: &Value) -> bool {
        if *n == 0 {
            *v = with.clone();
            return true;
        }
        *n -= 1;
        match v {
            Value::Object(m) => m.values_mut().any(|c| walk(c, n, with)),
            Value::Array(a) => a.iter_mut().any(|c| walk(c, n, with)),
            _ => false,
        }
    }
    let mut n = n;
    if !walk(v, &mut n, with) {
        *v = json!({"replaced": with});
    }
}
