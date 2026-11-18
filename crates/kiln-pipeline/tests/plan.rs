//! Planner tests, ported from the Go prototype (1ebe3ee).

use std::collections::HashMap;

use buffa::MessageField;
use kiln_cel::Checker;
use kiln_pipeline::plan::{Plan, Status, plan};
use kiln_pipeline::{Pipeline, compile, ir};

fn checker() -> Checker {
    Checker::new(kiln_proto::DESCRIPTOR_SET).expect("checker")
}

fn kiln_pipeline() -> Pipeline {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.kiln/pipeline.yaml"
    ))
    .unwrap();
    compile(".kiln/pipeline.yaml", &src, &mut checker()).unwrap_or_else(|d| panic!("{d}"))
}

fn statuses(p: &Plan) -> HashMap<String, Status> {
    let mut m = HashMap::new();
    for j in &p.jobs {
        m.insert(j.name.clone(), j.status);
        for s in &j.steps {
            m.insert(format!("{}/{}", j.name, s.name), s.status);
        }
    }
    m
}

fn push(branch: &str) -> ir::Event {
    ir::Event {
        r#type: "push".into(),
        branch: branch.into(),
        r#ref: format!("refs/heads/{branch}"),
        sha: "abcdef0123".into(),
        ..Default::default()
    }
}

fn tag(name: &str) -> ir::Event {
    ir::Event {
        r#type: "tag".into(),
        tag: name.into(),
        r#ref: format!("refs/tags/{name}"),
        sha: "abcdef0123".into(),
        ..Default::default()
    }
}

#[test]
fn plans_kilns_own_pipeline() {
    use Status::*;
    let p = kiln_pipeline();
    let pr = ir::Event {
        r#type: "pull_request".into(),
        r#ref: "refs/pull/7/head".into(),
        sha: "abcdef0123".into(),
        changed_files: vec!["proto/kiln/v1/event.proto".into()],
        pull_request: MessageField::some(ir::PullRequest {
            number: 7,
            base_branch: "master".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    // (name, event, triggered, expected statuses)
    type Case<'a> = (&'a str, ir::Event, bool, Vec<(&'a str, Status)>);
    let cases: Vec<Case> = vec![
        (
            "push to master",
            push("master"),
            true,
            vec![
                ("protos", Run),
                ("protos/buf breaking", Skip),
                ("test", Run),
                ("build", Run),
                ("release", Skip),
            ],
        ),
        ("push to other branch", push("feature"), false, vec![]),
        (
            "pull request changing protos",
            pr,
            true,
            vec![("protos/buf breaking", Run), ("release", Skip)],
        ),
        (
            "release tag",
            tag("v1.0.0"),
            true,
            vec![("build", Run), ("release", Runtime)],
        ),
        ("tag not matching", tag("nightly"), false, vec![]),
    ];
    for (name, ev, triggered, want) in cases {
        let r = plan(&p, &ev).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.triggered, triggered, "{name}: {}", r.trigger_reason);
        let got = statuses(&r);
        for (k, s) in want {
            assert_eq!(got.get(k), Some(&s), "{name}: {k}\n{r}");
        }
    }
}

#[test]
fn release_tag_renders_vars() {
    let r = plan(&kiln_pipeline(), &tag("v1.0.0")).unwrap();
    assert!(
        r.vars
            .contains(&("version".to_string(), "\"1.0.0\"".to_string())),
        "{:?}",
        r.vars
    );
    let out = r.to_string();
    assert!(out.contains("? release   needs build; image rust:1.99; if: vars.is_release && jobs.build.result == \"success\" depends on job results"), "{out}");
}

#[test]
fn skip_propagates_through_needs() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    if: \"false\"\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let out = plan(&p, &push("main")).unwrap().to_string();
    assert!(
        out.contains("✗ b  needs a; needs a, which is skipped"),
        "unexpected plan:\n{out}"
    );
}

#[test]
fn evaluation_errors_name_the_expression() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    if: event.pull_request.draft\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let err = plan(&p, &push("main")).unwrap_err().to_string();
    assert!(
        err.starts_with("job a: if: \"event.pull_request.draft\": field 'pull_request' is not set"),
        "{err}"
    );
}
