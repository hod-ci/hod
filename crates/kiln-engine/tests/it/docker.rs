//! The engine with real containers. Skipped when Docker isn't available,
//! unless `KILN_REQUIRE_DOCKER` is set.

use std::fs;
use std::sync::{Arc, Mutex};

use kiln_engine::{
    JobResult, Options, ReasonCode, Reporter, RunEvent, RunReport, Source, StepOutcome, run,
};
use kiln_executor::Docker;
use kiln_pipeline::ir;

const IMAGE: &str = "alpine:3.22";

#[derive(Default)]
struct Collect(Mutex<Vec<(String, String)>>);

impl Reporter for Collect {
    fn report(&self, e: RunEvent) {
        if let RunEvent::Log { job, line, .. } = e {
            self.0.lock().unwrap().push((job, line));
        }
    }
}

fn run_in_docker(
    name: &str,
    pipeline: &str,
    with_git: bool,
) -> Option<(RunReport, Vec<(String, String)>)> {
    if !Docker::available_for_tests() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("kiln-docker-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/web")).unwrap();
    fs::write(dir.join("src/web/page.txt"), "hello\n").unwrap();
    let mut source = Source::from_dir(&dir.join("src")).unwrap();
    if with_git {
        let git = dir.join("fake.git");
        fs::create_dir_all(&git).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        source.git_dir = Some(git);
    }
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
    let p =
        kiln_pipeline::compile("p.yaml", pipeline, &mut checker).unwrap_or_else(|d| panic!("{d}"));
    let opts = Options::new(source, dir.join("state"));
    let reporter = Arc::new(Collect::default());
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    };
    let report = run(&p, &ev, &opts, reporter.clone()).unwrap();
    let logs = reporter.0.lock().unwrap().clone();
    // Files written by containers may need the container's cleanup (chown) first; it ran in finish().
    let _ = fs::remove_dir_all(&dir);
    Some((report, logs))
}

fn lines(logs: &[(String, String)], job: &str) -> Vec<String> {
    logs.iter()
        .filter(|(j, _)| j == job)
        .map(|(_, l)| l.clone())
        .filter(|l| !l.starts_with("pulling "))
        .collect()
}

#[test]
fn steps_share_a_container_and_outputs_cross_jobs() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  build:
    image: {IMAGE}
    steps:
      - run: echo state > /tmp/marker && cat /etc/alpine-release | cut -d. -f1-2
      - run: cat /tmp/marker && pwd
        dir: web
      - run: mkdir -p dist && cp web/page.txt dist/ && echo "$KILN_WORKSPACE"
        outputs: [dist/]
  ship:
    needs: [build]
    image: {IMAGE}
    steps:
      - run: cat dist/page.txt && test ! -e /tmp/marker && echo fresh container
"#
    );
    let Some((r, logs)) = run_in_docker("share", &pipeline, false) else {
        return;
    };
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    assert_eq!(
        lines(&logs, "build"),
        ["3.22", "state", "/workspace/web", "/workspace"]
    );
    assert_eq!(lines(&logs, "ship"), ["hello", "fresh container"]);
}

#[test]
fn git_dir_is_mounted_read_only() {
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    steps:\n      - run: cat .git/HEAD && ! touch .git/x 2>/dev/null && echo read-only\n"
    );
    let Some((r, logs)) = run_in_docker("git", &pipeline, true) else {
        return;
    };
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    assert_eq!(lines(&logs, "a"), ["ref: refs/heads/main", "read-only"]);
}

#[test]
fn failing_container_step_and_missing_image() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  fails:
    image: {IMAGE}
    steps:
      - run: echo before; exit 7
  noimage:
    image: kiln.invalid/does-not-exist:never
    steps: [{{run: "true"}}]
"#
    );
    let Some((r, _)) = run_in_docker("fail", &pipeline, false) else {
        return;
    };
    let fails = r.job("fails").unwrap();
    assert_eq!(fails.result, JobResult::Failure);
    assert_eq!(fails.code, Some(ReasonCode::Script));
    assert_eq!(fails.steps[0].outcome, StepOutcome::Failure(7));
    let noimage = r.job("noimage").unwrap();
    // A setup problem is an error, which CEL and `kiln run` show as a
    // failure.
    assert_eq!(noimage.result, JobResult::Error);
    assert_eq!(noimage.result.cel(), "failure");
    assert_eq!(noimage.code, Some(ReasonCode::Setup));
    assert!(
        noimage.reason.contains("does-not-exist"),
        "{}",
        noimage.reason
    );
}
