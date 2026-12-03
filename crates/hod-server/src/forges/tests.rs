use super::*;

fn job(name: &str, status: JobStatus, result: Option<JobResult>, needs: &[&str]) -> Job {
    Job {
        id: Uuid::now_v7(),
        version: 0,
        name: name.into(),
        needs: needs.iter().map(|n| n.to_string()).collect(),
        runs_on: vec![],
        capabilities: vec![],
        protected: true,
        matrix_of: String::new(),
        matrix_index: 0,
        fail_fast: false,
        max_parallel: 0,
        group: None,
        group_joined: false,
        group_admitted: false,
        allowed: false,
        status,
        result,
        reason_code: None,
        reason: String::new(),
        attempt: 1,
        run_attempt: 1,
        queued_at: None,
        started_at: None,
        finished_at: None,
    }
}

#[test]
fn run_statuses() {
    let t = |m: i64| time::OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(m);
    let mut a = job("a", JobStatus::Ended, Some(JobResult::Success), &[]);
    a.started_at = Some(t(0));
    a.finished_at = Some(t(1));
    let b = job("b", JobStatus::Running, None, &[]);
    assert_eq!(
        run_status(&[a.clone(), b.clone()], false, true, 1, None),
        (StatusState::Pending, "1 of 2 jobs ended".into())
    );
    let mut b = job("b", JobStatus::Ended, Some(JobResult::Skipped), &[]);
    b.finished_at = Some(t(4));
    assert_eq!(
        run_status(&[a.clone(), b.clone()], false, true, 1, None),
        (StatusState::Success, "succeeded in 4m0s".into())
    );
    let c = job("t (x)", JobStatus::Ended, Some(JobResult::Error), &[]);
    let d = job("lint", JobStatus::Ended, Some(JobResult::Failure), &[]);
    assert_eq!(
        run_status(&[a.clone(), c, d], false, true, 1, None),
        (StatusState::Failure, "failed: t (x), lint".into())
    );
    let q = job("q", JobStatus::Queued, None, &[]);
    assert_eq!(run_status(&[q], false, false, 1, None).1, "queued");
    // After a rerun, only this attempt's jobs time it.
    let mut r = job("r", JobStatus::Ended, Some(JobResult::Success), &[]);
    r.run_attempt = 2;
    r.started_at = Some(t(60));
    r.finished_at = Some(t(62));
    assert_eq!(
        run_status(&[a.clone(), r], false, true, 2, None).1,
        "succeeded in 2m0s"
    );
    // A rerun fail_fast instance that succeeded leaves its siblings
    // cancelled, and so does a job its concurrency group superseded:
    // nothing failed.
    let x = job("t (b)", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
    assert_eq!(
        run_status(&[a.clone(), x.clone()], false, true, 1, None),
        (StatusState::Cancelled, "cancelled: t (b)".into())
    );
    assert_eq!(
        run_status(&[a, x], true, true, 1, None),
        (StatusState::Cancelled, "cancelled".into())
    );
}

#[test]
fn matrix_job_statuses() {
    let mut a = job("t (a)", JobStatus::Running, None, &[]);
    a.matrix_of = "t".into();
    let mut b = job("t (b)", JobStatus::Waiting, None, &[]);
    b.matrix_of = "t".into();
    b.max_parallel = 1;
    let mut c = job("t (c)", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
    c.reason = "fail_fast: t (a) failed".into();
    let u = job("u", JobStatus::Pending, None, &["t (a)", "t (b)"]);
    let jobs = [a, b.clone(), c.clone(), u.clone()];
    assert_eq!(
        job_status(&u, &jobs),
        (StatusState::Pending, "waiting for t".into())
    );
    assert_eq!(
        job_status(&b, &jobs).1,
        "waiting for a free slot (max_parallel 1)"
    );
    assert_eq!(job_status(&c, &jobs).1, "fail_fast: t (a) failed");
}

#[test]
fn job_statuses() {
    let build = job("build", JobStatus::Running, None, &[]);
    let lint = job("lint", JobStatus::Ended, Some(JobResult::Success), &[]);
    let test = job("test", JobStatus::Pending, None, &["build", "lint"]);
    let jobs = [build.clone(), lint.clone(), test.clone()];
    assert_eq!(
        job_status(&test, &jobs),
        (StatusState::Pending, "waiting for build".into())
    );
    assert_eq!(
        job_status(&build, &jobs),
        (StatusState::Pending, "running".into())
    );
    let mut retried = build.clone();
    retried.attempt = 2;
    assert_eq!(job_status(&retried, &jobs).1, "running (attempt 2)");
    assert_eq!(job_status(&lint, &jobs).0, StatusState::Success);

    let mut failed = job("x", JobStatus::Ended, Some(JobResult::Failure), &[]);
    failed.reason = "step 1 (make) failed with exit code 2".into();
    assert_eq!(
        job_status(&failed, &[]),
        (
            StatusState::Failure,
            "step 1 (make) failed with exit code 2".into()
        )
    );
    let error = job("x", JobStatus::Ended, Some(JobResult::Error), &[]);
    assert_eq!(job_status(&error, &[]).0, StatusState::Error);
    let cancelled = job("x", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
    assert_eq!(
        job_status(&cancelled, &[]),
        (StatusState::Cancelled, "cancelled".into())
    );
    let skipped = job("x", JobStatus::Ended, Some(JobResult::Skipped), &[]);
    assert_eq!(job_status(&skipped, &[]).0, StatusState::Skipped);

    let mut allowed = failed.clone();
    allowed.allowed = true;
    assert_eq!(
        job_status(&allowed, &[]),
        (
            StatusState::Success,
            "failed, allowed: step 1 (make) failed with exit code 2".into()
        )
    );
    let mut timed_out = job("x", JobStatus::Ended, Some(JobResult::TimedOut), &[]);
    timed_out.reason = "the job ran out of time (30m)".into();
    assert_eq!(
        job_status(&timed_out, &[]),
        (
            StatusState::TimedOut,
            "the job ran out of time (30m)".into()
        )
    );
    let mut grouped = job("deploy", JobStatus::Waiting, None, &[]);
    grouped.group = Some("prod".into());
    grouped.group_joined = true;
    assert_eq!(
        job_status(&grouped, &[]).1,
        "waiting for concurrency group prod"
    );
    // An allowed failure doesn't fail the run's status.
    let mut ok = job("a", JobStatus::Ended, Some(JobResult::Success), &[]);
    ok.started_at = Some(time::OffsetDateTime::UNIX_EPOCH);
    ok.finished_at = Some(time::OffsetDateTime::UNIX_EPOCH);
    assert_eq!(
        run_status(&[ok, allowed], false, true, 1, None).0,
        StatusState::Success
    );
}

#[test]
fn durations_and_backoff() {
    assert_eq!(duration(time::Duration::seconds(45)), "45s");
    assert_eq!(duration(time::Duration::seconds(192)), "3m12s");
    assert_eq!(duration(time::Duration::seconds(3720)), "1h2m");
    let max = Duration::from_secs(300);
    assert_eq!(backoff(0, max), Duration::from_secs(1));
    assert_eq!(backoff(3, max), Duration::from_secs(8));
    assert_eq!(backoff(30, max), max);
}
