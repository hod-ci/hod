use kiln_api::ReasonCode;

use super::*;

#[test]
fn job_names_are_quoted_for_the_shell() {
    assert_eq!(shell_word("test"), "test");
    assert_eq!(shell_word("test (linux, 1.22)"), "'test (linux, 1.22)'");
    assert_eq!(shell_word("t (it's)"), r"'t (it'\''s)'");
}

fn run() -> Run {
    let t = |s: i64| OffsetDateTime::from_unix_timestamp(1_800_000_000 + s).unwrap();
    let job = |name: &str, status, result, start: Option<i64>, end: Option<i64>| Job {
        id: "j".into(),
        version: 0,
        name: name.into(),
        matrix_of: None,
        concurrency_group: None,
        needs: vec![],
        status,
        result,
        reason_code: (result == Some(JobResult::Failure)).then_some(ReasonCode::Script),
        allowed: false,
        reason: if result == Some(JobResult::Failure) {
            "step test exited with 101".into()
        } else {
            String::new()
        },
        attempt: 1,
        run_attempt: 1,
        queued_at: None,
        started_at: start.map(t),
        finished_at: end.map(t),
        outputs: Default::default(),
        attempts: vec![],
    };
    Run {
        id: "r".into(),
        version: 0,
        org: "acme".into(),
        project: "api".into(),
        number: 412,
        repo_url: "https://x.test/api".into(),
        status: RunStatus::Ended,
        result: Some(RunResult::Failure),
        attempt: 1,
        trigger: "push".into(),
        sha: "0123456789abcdef0123456789abcdef01234567".into(),
        git_ref: "refs/heads/main".into(),
        title: String::new(),
        actor: String::new(),
        created_at: t(0),
        started_at: Some(t(2)),
        finished_at: Some(t(92)),
        concurrency_group: None,
        reason: String::new(),
        jobs: vec![
            job(
                "build",
                JobStatus::Ended,
                Some(JobResult::Success),
                Some(2),
                Some(47),
            ),
            job(
                "test",
                JobStatus::Ended,
                Some(JobResult::Failure),
                Some(47),
                Some(92),
            ),
        ],
    }
}

#[test]
fn shows_a_failed_run() {
    let run = run();
    let now = run.finished_at.unwrap() + time::Duration::minutes(2);
    let failures = [Failure {
        job: "test".into(),
        step: Some(("cargo test".into(), Some(101))),
    }];
    let text = format!(
        "{}{}{}",
        header(&run, now),
        jobs(&run, now, true),
        explain(&run, &failures)
    );
    insta::assert_snapshot!(text, @r#"
    api#412 failure · main 0123456789ab · push · 3m32s ago, took 1m30s
      JOB      STATE    TIME  WHY
      ✓ build  success  45s
      ✗ test   failure  45s   step test exited with 101 (script)

    test failed (exit 101) at step: cargo test
      kiln logs api#412 --job test
    "#);
}

#[test]
fn shows_outputs() {
    let mut run = run();
    let build = &mut run.jobs[0];
    build.outputs = [
        ("version", serde_json::json!("1.2.0")),
        ("publish", serde_json::json!(true)),
        ("targets", serde_json::json!(["linux", "macos"])),
        ("notes", serde_json::json!("x".repeat(100))),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    insta::assert_snapshot!(outputs(&run), @r#"

    build outputs
      notes    "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx…
      publish  true
      targets  ["linux","macos"]
      version  "1.2.0"
    "#);
}

#[test]
fn marks_allowed_failures() {
    let mut run = run();
    let test = run.jobs.iter_mut().find(|j| j.name == "test").unwrap();
    test.allowed = true;
    run.result = Some(RunResult::Success);
    let now = run.finished_at.unwrap();
    insta::assert_snapshot!(jobs(&run, now, true), @r"
      JOB      STATE              TIME  WHY
      ✓ build  success            45s
      ! test   failure (allowed)  45s   step test exited with 101 (script)
    ");
    assert!(run.jobs.iter().all(|j| !failed(j)));
}

#[test]
fn shows_why_a_run_waits() {
    let mut run = run();
    run.status = RunStatus::Waiting;
    run.result = None;
    run.finished_at = None;
    run.concurrency_group = Some("prod".into());
    run.reason = "waiting for concurrency group prod (run #411 holds it)".into();
    let now = run.created_at + time::Duration::seconds(5);
    insta::assert_snapshot!(header(&run, now), @r"
    api#412 waiting · main 0123456789ab · push · started 5s ago
      waiting for concurrency group prod (run #411 holds it)
    ");
}

#[test]
fn each_event_is_a_change_and_comments_are_not() {
    let (tx, rx) = mpsc::channel();
    let stream = ": keep-alive\n\nevent: hello\ndata: {}\n\nevent: job\ndata: {}\n\n: ping\n\n";
    assert!(send_events(stream.as_bytes(), &tx));
    assert_eq!(rx.try_iter().count(), 2);
    drop(rx);
    assert!(!send_events("event: run\ndata: {}\n\n".as_bytes(), &tx));
}
