use super::*;

/// A job; `state` is a status, or `ended:<result>`.
fn job(name: &str, state: &str, attempt: i32) -> Job {
    let (status, result) = match state.split_once(':') {
        Some((s, r)) => (s, Some(r.parse().unwrap())),
        None => (state, None),
    };
    Job {
        id: Uuid::now_v7(),
        version: 0,
        name: name.into(),
        needs: vec![],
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
        status: status.parse().unwrap(),
        result,
        reason_code: None,
        reason: String::new(),
        attempt,
        run_attempt: 1,
        queued_at: None,
        started_at: None,
        finished_at: None,
    }
}

/// A run's status and result as text.
fn strs(
    (status, result, started): (RunStatus, Option<RunResult>, bool),
) -> (&'static str, Option<&'static str>, bool) {
    (status.as_str(), result.map(RunResult::as_str), started)
}

fn needs(mut j: Job, n: &[&str]) -> Job {
    j.needs = n.iter().map(|s| s.to_string()).collect();
    j
}

/// Instance `index` of matrix `group`, in `state`.
fn instance(group: &str, index: i32, state: &str) -> Job {
    let mut j = job(&format!("{group} ({index})"), state, 1);
    j.matrix_of = group.into();
    j.matrix_index = index;
    j
}

fn by_name<'a>(jobs: &'a [Job], changes: &[Change]) -> Vec<(&'a str, String)> {
    changes
        .iter()
        .map(|(id, to)| {
            let name = jobs.iter().find(|j| j.id == *id).unwrap().name.as_str();
            let to = match to {
                To::Queued => "queued".to_string(),
                To::Waiting => "waiting".into(),
                To::Join => "joins".into(),
                To::Canceling(e) => format!("canceling: {}", e.reason),
                To::Ended(e) => format!("{}: {}", e.result, e.reason),
            };
            (name, to)
        })
        .collect()
}

#[test]
fn fail_fast_cancels_the_rest_of_the_matrix() {
    let mut jobs = vec![
        instance("t", 1, "ended:failure"),
        instance("t", 2, "running"),
        instance("t", 3, "queued"),
        instance("t", 4, "pending"),
        instance("t", 5, "ended:success"),
        instance("u", 1, "queued"),
    ];
    for j in &mut jobs[..5] {
        j.fail_fast = true;
    }
    assert_eq!(
        by_name(&jobs, &fail_fast_changes(&jobs, 1)),
        [
            ("t (2)", "canceling: fail_fast: t (1) failed".into()),
            ("t (3)", "cancelled: fail_fast: t (1) failed".into()),
            ("t (4)", "cancelled: fail_fast: t (1) failed".into()),
        ]
    );
    // A failure of an earlier run attempt doesn't count.
    assert!(fail_fast_changes(&jobs, 2).is_empty());
    // Nor does cancelled.
    jobs[0].result = Some(JobResult::Cancelled);
    assert!(fail_fast_changes(&jobs, 1).is_empty());
}

#[test]
fn max_parallel_holds_instances_back_in_order() {
    let mut jobs = vec![
        instance("t", 1, "running"),
        instance("t", 2, "waiting"),
        instance("t", 3, "queued"),
        instance("t", 4, "queued"),
        instance("t", 5, "canceling"),
    ];
    for j in &mut jobs {
        j.max_parallel = 3;
    }
    // Running and canceling hold two slots; the queued ones go first.
    assert_eq!(
        by_name(&jobs, &limit_parallel(&jobs, None)),
        [
            ("t (3)", "queued".into()),
            ("t (4)", "waiting".into()),
            ("t (2)", "waiting".into()),
        ]
    );
    jobs[0].status = JobStatus::Ended;
    jobs[4].status = JobStatus::Ended;
    assert_eq!(
        by_name(&jobs, &limit_parallel(&jobs, None)),
        [
            ("t (3)", "queued".into()),
            ("t (4)", "queued".into()),
            ("t (2)", "queued".into()),
        ]
    );
}

#[test]
fn max_parallel_gives_no_slot_to_an_instance_waiting_for_its_group() {
    let mut jobs = vec![
        instance("deploy", 1, "queued"),
        instance("deploy", 2, "queued"),
        instance("deploy", 3, "queued"),
    ];
    for (j, env) in jobs.iter_mut().zip(["a", "b", "c"]) {
        j.max_parallel = 1;
        j.group = Some(format!("deploy-{env}"));
    }
    // (1) and (2) are ready, neither admitted: they join their groups and
    // take no slot; (3) has no group and takes it.
    jobs[2].group = None;
    assert_eq!(
        by_name(&jobs, &limit_parallel(&jobs, None)),
        [
            ("deploy (1)", "joins".into()),
            ("deploy (2)", "joins".into()),
            ("deploy (3)", "queued".into()),
        ]
    );
    // deploy-a is held elsewhere; deploy-b admits (2): it gets the slot
    // (3) would take otherwise, in matrix order.
    jobs[0].status = JobStatus::Waiting;
    jobs[0].group_joined = true;
    jobs[1].status = JobStatus::Waiting;
    jobs[1].group_joined = true;
    jobs[1].group_admitted = true;
    jobs[2].status = JobStatus::Waiting;
    assert_eq!(
        by_name(&jobs, &limit_parallel(&jobs, None)),
        [
            ("deploy (1)", "joins".into()),
            ("deploy (2)", "queued".into()),
            ("deploy (3)", "waiting".into()),
        ]
    );
    // A group that is the run's own rides on the run's admission.
    for j in &mut jobs {
        j.group = Some("prod".into());
        j.group_admitted = false;
    }
    assert_eq!(
        by_name(&jobs, &limit_parallel(&jobs, Some("prod"))),
        [
            ("deploy (1)", "queued".into()),
            ("deploy (2)", "waiting".into()),
            ("deploy (3)", "waiting".into()),
        ]
    );
}

#[test]
fn rerunning_a_matrix_by_its_key_reruns_every_instance() {
    let jobs = vec![
        instance("t", 1, "ended:success"),
        instance("t", 2, "ended:failure"),
        needs(job("u", "ended:skipped", 0), &["t (1)", "t (2)"]),
        job("v", "ended:success", 1),
    ];
    let names = |which| {
        let picked = rerun_set(&jobs, &which);
        let mut n: Vec<&str> = jobs
            .iter()
            .filter(|j| picked.contains(&j.id))
            .map(|j| j.name.as_str())
            .collect();
        n.sort();
        n
    };
    assert_eq!(names(Rerun::Job("t".into())), ["t (1)", "t (2)", "u"]);
    assert_eq!(names(Rerun::Failed), ["t (2)", "u"]);
}

#[test]
fn run_status_follows_jobs() {
    // Here a job that has had an attempt stands for a run that had
    // started before this change.
    let s = |jobs: &[Job], c| strs(derive_status(jobs, c, jobs.iter().any(|j| j.attempt > 0)));
    assert_eq!(
        s(&[job("a", "pending", 0), job("b", "queued", 0)], false),
        ("queued", None, false)
    );
    assert_eq!(
        s(&[job("a", "assigned", 1), job("b", "pending", 0)], false),
        ("running", None, true)
    );
    assert_eq!(
        s(
            &[job("a", "ended:success", 1), job("b", "ended:skipped", 0)],
            false
        ),
        ("ended", Some("success"), true)
    );
    assert_eq!(
        s(
            &[job("a", "ended:success", 1), job("b", "ended:failure", 1)],
            false
        ),
        ("ended", Some("failure"), true)
    );
    // A job its concurrency group superseded: nothing failed.
    assert_eq!(
        s(
            &[job("a", "ended:success", 1), job("b", "ended:cancelled", 0)],
            false
        ),
        ("ended", Some("cancelled"), true)
    );
    assert_eq!(
        s(
            &[job("a", "ended:failure", 1), job("b", "ended:cancelled", 0)],
            false
        ),
        ("ended", Some("failure"), true)
    );
    assert_eq!(
        s(&[job("a", "ended:error", 3)], false),
        ("ended", Some("failure"), true)
    );
    assert_eq!(
        s(&[job("a", "ended:cancelled", 0)], true),
        ("ended", Some("cancelled"), false)
    );
    // Cancelled, with a job still winding down on its runner.
    assert_eq!(
        s(
            &[job("a", "canceling", 1), job("b", "ended:cancelled", 0)],
            true
        ),
        ("canceling", None, true)
    );
    assert_eq!(
        s(
            &[job("a", "ended:failure", 1), job("b", "ended:cancelled", 0)],
            true
        ),
        ("ended", Some("cancelled"), true)
    );
    // A run that was cancelled but whose jobs all succeeded succeeded.
    assert_eq!(
        s(&[job("a", "ended:success", 1)], true),
        ("ended", Some("success"), true)
    );
    // A job that failed without running (its if: errored) doesn't start the run.
    assert_eq!(
        s(&[job("a", "ended:failure", 0)], false),
        ("ended", Some("failure"), false)
    );
    // A rerun: jobs keep their attempts, but the new run attempt hasn't
    // started until one of its jobs is assigned.
    let rerun = [job("a", "ended:success", 1), job("b", "queued", 2)];
    assert_eq!(
        strs(derive_status(&rerun, false, false)),
        ("queued", None, false)
    );
    let rerun = [job("a", "ended:success", 1), job("b", "assigned", 3)];
    assert_eq!(
        strs(derive_status(&rerun, false, false)),
        ("running", None, true)
    );
}

#[test]
fn job_results_for_cel() {
    let ended = |r| job_result(JobStatus::Ended, Some(r), false);
    assert_eq!(ended(JobResult::Success), Some("success"));
    assert_eq!(ended(JobResult::Error), Some("failure"));
    assert_eq!(ended(JobResult::TimedOut), Some("failure"));
    assert_eq!(job_result(JobStatus::Running, None, false), None);
    let allowed = job_result(JobStatus::Ended, Some(JobResult::Failure), true);
    assert_eq!(allowed, Some("success"), "an allowed failure");
}

#[test]
fn cancelling_ends_unassigned_jobs_and_winds_down_the_rest() {
    let jobs = [
        job("p", "pending", 0),
        job("q", "queued", 0),
        job("a", "assigned", 1),
        job("r", "running", 1),
        job("e", "ended:success", 1),
    ];
    let why = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
    let changes = cancel_unstarted(&jobs, &why);
    let to = |name: &str| {
        let id = jobs.iter().find(|j| j.name == name).unwrap().id;
        changes
            .iter()
            .find(|(j, _)| *j == id)
            .map(|(_, t)| t.clone())
    };
    assert_eq!(to("p"), Some(To::Ended(why.clone())));
    assert_eq!(to("q"), Some(To::Ended(why.clone())));
    assert_eq!(to("a"), Some(To::Canceling(why.clone())));
    assert_eq!(to("r"), Some(To::Canceling(why)));
    assert_eq!(to("e"), None);
}

#[test]
fn rerun_picks_failures_and_their_dependents() {
    let jobs = [
        job("build", "ended:success", 1),
        needs(job("flaky", "ended:error", 2), &["build"]),
        needs(job("test", "ended:skipped", 0), &["flaky"]),
        needs(job("deploy", "ended:skipped", 0), &["test"]),
        needs(job("lint", "ended:success", 1), &["build"]),
        job("cancelled", "ended:cancelled", 1),
    ];
    let names = |set: HashSet<Uuid>| {
        let mut n: Vec<&str> = jobs
            .iter()
            .filter(|j| set.contains(&j.id))
            .map(|j| j.name.as_str())
            .collect();
        n.sort();
        n
    };
    assert_eq!(
        names(rerun_set(&jobs, &Rerun::Failed)),
        ["cancelled", "deploy", "flaky", "test"]
    );
    assert_eq!(names(rerun_set(&jobs, &Rerun::All)).len(), jobs.len());
    // One job, even one that succeeded, and what needs it.
    assert_eq!(
        names(rerun_set(&jobs, &Rerun::Job("build".into()))),
        ["build", "deploy", "flaky", "lint", "test"]
    );
    let ok = [job("a", "ended:success", 1), job("b", "ended:skipped", 0)];
    assert!(rerun_set(&ok, &Rerun::Failed).is_empty());
}
