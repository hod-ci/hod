//! End-to-end tests of the kiln binary.

use std::path::PathBuf;
use std::process::{Command, Output};

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn kiln(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kiln"))
        .args(args)
        .current_dir(repo())
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn temp_file(name: &str, contents: &str) -> String {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, contents).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn validate_ok() {
    let out = kiln(&["validate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with(".kiln/pipeline.yaml: ok (6 jobs"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn validate_reports_problems() {
    let f = temp_file(
        "bad.yaml",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - rnu: make\n",
    );
    let out = kiln(&["validate", "--file", &f]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!(
            "{f}:6:9: job a: step 1: unknown key \"rnu\" (did you mean \"run\"?)"
        )),
        "{err}"
    );
    assert!(err.ends_with("2 problems\n"), "{err}");
}

#[test]
fn plan_tag() {
    let out = kiln(&["plan", "--event", "tag", "--ref", "v1.0.0"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    assert!(s.contains("trigger: on.push.tags matches \"v*\""), "{s}");
    assert!(s.contains("version        = \"1.0.0\""), "{s}");
    assert!(s.contains("? release"), "{s}");
}

#[test]
fn plan_tag_needs_ref() {
    let out = kiln(&["plan", "--event", "tag"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--event tag needs --ref"));
}

#[test]
fn plan_event_file() {
    let f = temp_file(
        "event.json",
        r#"{"type": "pull_request", "ref": "refs/pull/3/head", "sha": "0123456789",
            "changedFiles": ["proto/kiln/v1/pipeline.proto"], "pullRequest": {"number": "3", "baseBranch": "master"}}"#,
    );
    let out = kiln(&["plan", "--event-file", &f]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    assert!(s.contains("protos_changed = true"), "{s}");
    assert!(s.contains("✓ buf breaking"), "{s}");
}

#[test]
fn compile_prints_ir_json() {
    let out = kiln(&["compile"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ir: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ir["sourcePath"], ".kiln/pipeline.yaml");
    assert_eq!(ir["jobs"].as_array().unwrap().len(), 6);
    assert_eq!(ir["vars"][0]["expr"]["resultType"], "bool");
}

#[test]
fn missing_file() {
    let out = kiln(&["validate", "--file", "nope.yaml"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).starts_with("kiln: nope.yaml:"));
}
