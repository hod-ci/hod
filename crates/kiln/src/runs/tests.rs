use kiln_api::{Job, JobResult, JobStatus, ReasonCode, RunResult, RunStatus};

use super::*;

#[test]
fn shows_runs() {
    let job =
        |name: &str, status: JobStatus, end: Option<(JobResult, ReasonCode)>, reason: &str| Job {
            id: String::new(),
            version: 0,
            name: name.into(),
            matrix_of: None,
            concurrency_group: None,
            needs: vec![],
            status,
            result: end.map(|e| e.0),
            reason_code: end.map(|e| e.1),
            allowed: false,
            reason: reason.into(),
            attempt: 0,
            run_attempt: 2,
            queued_at: None,
            started_at: None,
            finished_at: None,
            outputs: Default::default(),
            attempts: vec![],
        };
    let run = Run {
        id: "0193".into(),
        version: 0,
        org: "default".into(),
        project: "app".into(),
        number: 7,
        repo_url: String::new(),
        status: RunStatus::Running,
        result: None,
        attempt: 2,
        trigger: "manual".into(),
        sha: "0123456789abcdef0123".into(),
        git_ref: "refs/heads/main".into(),
        title: String::new(),
        actor: String::new(),
        created_at: time::OffsetDateTime::UNIX_EPOCH,
        started_at: None,
        finished_at: None,
        concurrency_group: None,
        reason: String::new(),
        jobs: vec![
            job("build", JobStatus::Queued, None, ""),
            job(
                "docs",
                JobStatus::Ended,
                Some((JobResult::Skipped, ReasonCode::Condition)),
                "if: false is false",
            ),
            job(
                "test",
                JobStatus::Ended,
                Some((JobResult::Error, ReasonCode::Checkout)),
                "checkout failed: no such commit",
            ),
        ],
    };
    insta::assert_snapshot!(show_run(&run), @"
    run app #7 running: refs/heads/main at 0123456789ab (manual, attempt 2)
      id 0193
      build  queued
      docs   skipped   if: false is false (condition)
      test   error     checkout failed: no such commit (checkout)
    ");
}

fn run(
    project: &str,
    number: i64,
    (status, result): (RunStatus, Option<RunResult>),
    age: i64,
    took: Option<i64>,
) -> Run {
    let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
    let created = now - time::Duration::seconds(age);
    Run {
        id: String::new(),
        version: 0,
        org: "default".into(),
        project: project.into(),
        number,
        repo_url: String::new(),
        status,
        result,
        attempt: 1,
        trigger: "manual".into(),
        sha: "0123456789abcdef0123456789abcdef01234567".into(),
        git_ref: "refs/heads/main".into(),
        title: String::new(),
        actor: String::new(),
        created_at: created,
        started_at: took.map(|_| created + time::Duration::seconds(2)),
        finished_at: took
            .filter(|t| *t >= 0)
            .map(|t| created + time::Duration::seconds(2 + t)),
        concurrency_group: None,
        reason: String::new(),
        jobs: vec![],
    }
}

#[test]
fn runs_table() {
    let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
    let runs = [
        run("kiln", 13, (RunStatus::Canceling, None), 80, Some(-1)),
        run("kiln", 12, (RunStatus::Running, None), 75, Some(-1)),
        run(
            "kiln",
            11,
            (RunStatus::Ended, Some(RunResult::Success)),
            7300,
            Some(312),
        ),
        run(
            "kiln",
            10,
            (RunStatus::Ended, Some(RunResult::Failure)),
            9000,
            Some(40),
        ),
        run("web-app", 3, (RunStatus::Queued, None), 5, None),
    ];
    insta::assert_snapshot!(show_runs(&runs, now), @"
    RUN        STATUS     REF   COMMIT        CREATED    TOOK
    kiln#13    canceling  main  0123456789ab  1m20s ago  1m18s…
    kiln#12    running    main  0123456789ab  1m15s ago  1m13s…
    kiln#11    success    main  0123456789ab  2h01m ago  5m12s
    kiln#10    failure    main  0123456789ab  2h30m ago  40s
    web-app#3  queued     main  0123456789ab  5s ago     -
    ");
    assert_eq!(show_runs(&[], now), "no runs\n");
}

#[test]
fn run_names() {
    assert_eq!(parse_run("kiln#12"), Ok(("kiln".into(), 12)));
    assert_eq!(
        parse_run("a#b#3"),
        Err("\"a#b#3\": \"a#b\" is not a project name".into())
    );
    assert!(
        parse_run("kiln")
            .unwrap_err()
            .contains("<project>#<number>")
    );
    assert!(
        parse_run("kiln#x")
            .unwrap_err()
            .contains("not a run number")
    );
}
