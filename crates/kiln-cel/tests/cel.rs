//! kiln-cel against Kiln's real descriptors and generated types.

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use buffa::{Message, MessageField};
use kiln_cel::{Activation, Checker, Decl, Evaluator, Outcome, Reflector, Value};
use kiln_proto::kiln::v1::{Event, PullRequest};

fn checker() -> Checker {
    Checker::new(kiln_proto::DESCRIPTOR_SET).expect("checker")
}

fn event_decls() -> Vec<Decl> {
    vec![
        Decl::new("event", "kiln.v1.Event"),
        Decl::new("jobs", "map(string, kiln.v1.JobResult)"),
        Decl::new("vars.is_tag", "bool"),
    ]
}

#[test]
fn check_types() {
    let mut c = checker();
    let cases = [
        ("event.ref.startsWith('refs/tags/')", "bool"),
        ("vars.is_tag ? event.tag : 'dev'", "string"),
        ("event.changed_files", "list(string)"),
        ("event.pull_request", "kiln.v1.PullRequest"),
        ("jobs.build.result == 'success'", "bool"),
        ("size(event.changed_files)", "int"),
        ("cel.bind(r, event.repository, r.full_name)", "string"),
    ];
    for (src, want) in cases {
        let r = c.check(src, &event_decls()).unwrap();
        assert!(r.issues.is_empty(), "{src}: {:?}", r.issues);
        assert_eq!(r.result_type.as_deref(), Some(want), "{src}");
    }
}

#[test]
fn check_errors_have_offsets() {
    let mut c = checker();
    let r = c.check("event.pul_request.draft", &event_decls()).unwrap();
    assert_eq!(r.result_type, None);
    assert_eq!(r.issues.len(), 1);
    assert!(
        r.issues[0].message.contains("pul_request"),
        "{:?}",
        r.issues
    );
    assert_eq!(r.issues[0].offset, 5, "points at the '.' before the field");

    let r = c
        .check("event.ref.substring(0, 'x')", &event_decls())
        .unwrap();
    assert!(
        r.issues[0].message.contains("no matching overload"),
        "{:?}",
        r.issues
    );

    let r = c.check("event.ref ==", &event_decls()).unwrap();
    assert!(
        r.issues[0].message.contains("Syntax error"),
        "{:?}",
        r.issues
    );
}

#[test]
fn cost_is_bounded() {
    let mut c = checker();
    let r = c
        .check(
            "event.changed_files.exists(f, f.startsWith('proto/'))",
            &event_decls(),
        )
        .unwrap();
    assert!(
        r.cost.max > 1 && r.cost.max <= kiln_cel::COST_LIMIT,
        "{:?}",
        r.cost
    );
    let r = c
        .check(
            "event.changed_files.all(a, event.changed_files.all(b, a != b + a))",
            &event_decls(),
        )
        .unwrap();
    assert!(
        r.cost.max > kiln_cel::COST_LIMIT,
        "nested loops must exceed the limit: {:?}",
        r.cost
    );
}

fn event_value(ev: &Event) -> Value {
    Reflector::new(kiln_proto::DESCRIPTOR_SET)
        .unwrap()
        .message("kiln.v1.Event", &ev.encode_to_vec())
        .unwrap()
}

#[test]
fn evaluate_with_reflected_event() {
    let ev = Event {
        r#type: "pull_request".into(),
        r#ref: "refs/pull/7/head".into(),
        changed_files: vec!["proto/kiln/v1/event.proto".into()],
        pull_request: MessageField::some(PullRequest {
            number: 7,
            base_branch: "master".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let e = Evaluator::new();
    let act = Activation::new()
        .set("event", event_value(&ev))
        .unknown("jobs");
    let eval = |src: &str| e.eval(src, &act).unwrap();
    assert_eq!(
        eval("has(event.pull_request) && event.pull_request.base_branch == 'master'"),
        Outcome::Value(Value::Bool(true))
    );
    assert_eq!(
        eval("event.pull_request.number"),
        Outcome::Value(Value::Int(7))
    );
    assert_eq!(eval("has(event.actor)"), Outcome::Value(Value::Bool(false)));
    assert_eq!(
        eval("event.changed_files.exists(f, f.startsWith('proto/'))"),
        Outcome::Value(Value::Bool(true))
    );
    assert_eq!(eval("jobs.build.result == 'success'"), Outcome::Unknown);
    assert_eq!(
        eval("false && jobs.build.result == 'success'"),
        Outcome::Value(Value::Bool(false))
    );
}

#[test]
fn unset_message_error_suggests_has() {
    let e = Evaluator::new();
    let act = Activation::new().set("event", event_value(&Event::default()));
    let err = e.eval("event.pull_request.draft", &act).unwrap_err();
    assert!(err.0.contains("has()"), "{err}");
}

#[test]
fn text_conversion() {
    assert_eq!(kiln_cel::to_text(&Value::Float(2.0)).as_deref(), Some("2"));
    assert_eq!(
        kiln_cel::to_text(&Value::Float(2.5)).as_deref(),
        Some("2.5")
    );
    assert_eq!(kiln_cel::to_text(&Value::UInt(3)).as_deref(), Some("3"));
    assert_eq!(kiln_cel::to_text(&Value::List(Default::default())), None);
}

#[test]
fn changed_checks_as_bool_with_one_to_ten_patterns() {
    let mut c = checker();
    for src in [
        "changed('proto/**')",
        "changed('proto/**', 'buf.yaml')",
        "changed('a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j')",
        "vars.is_tag || changed('docs')",
    ] {
        let r = c.check(src, &event_decls()).unwrap();
        assert!(r.issues.is_empty(), "{src}: {:?}", r.issues);
        assert_eq!(r.result_type.as_deref(), Some("bool"), "{src}");
    }
    for src in [
        "changed()",
        "changed(1)",
        "changed(['proto/**'])",
        "changed('a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k')",
    ] {
        let r = c.check(src, &event_decls()).unwrap();
        assert!(!r.issues.is_empty(), "{src} should not check");
    }
}

#[test]
fn changed_matches_changed_files() {
    let e = Evaluator::new();
    let eval = |files: &[&str], src: &str| {
        let ev = Event {
            changed_files: files.iter().map(|f| f.to_string()).collect(),
            ..Default::default()
        };
        let act = Activation::new().set("event", event_value(&ev));
        e.eval(src, &act).unwrap()
    };
    let yes = Outcome::Value(Value::Bool(true));
    let no = Outcome::Value(Value::Bool(false));
    let files = ["proto/kiln/v1/event.proto", "README.md"];
    assert_eq!(eval(&files, "changed('proto/**')"), yes);
    assert_eq!(eval(&files, "changed('proto')"), yes, "a directory");
    assert_eq!(eval(&files, "changed('buf.yaml', '*.md')"), yes);
    assert_eq!(eval(&files, "changed('docs/**')"), no);
    assert_eq!(
        eval(&files, "changed('*.proto')"),
        no,
        "* stays in one segment"
    );
    assert_eq!(eval(&files, "changed('**/*.proto')"), yes);
    // Kiln doesn't know what changed: run.
    assert_eq!(eval(&[], "changed('docs/**')"), yes);
    // A bad pattern is an evaluation error (the pipeline compiler catches
    // it earlier).
    let ev = Event::default();
    let act = Activation::new().set("event", event_value(&ev));
    assert!(e.eval("changed('[a-')", &act).is_err());
}
