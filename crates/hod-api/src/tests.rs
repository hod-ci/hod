use super::*;

#[test]
fn json_shape() {
    let run = Run {
        id: "r".into(),
        version: 7,
        org: "default".into(),
        project: "app".into(),
        number: 3,
        repo_url: "https://x.test/app".into(),
        status: RunStatus::Queued,
        result: None,
        attempt: 1,
        trigger: "manual".into(),
        sha: "abc".into(),
        git_ref: "refs/heads/main".into(),
        title: "Fix the build".into(),
        actor: "maya".into(),
        created_at: OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap(),
        started_at: None,
        finished_at: None,
        concurrency_group: None,
        reason: String::new(),
        jobs: vec![],
    };
    let v = serde_json::to_value(&run).unwrap();
    assert_eq!(v["status"], "queued");
    assert_eq!(v["version"], 7);
    assert_eq!(v["ref"], "refs/heads/main");
    assert_eq!(v["title"], "Fix the build");
    assert_eq!(v["actor"], "maya");
    assert_eq!(v["created_at"], "2027-01-15T08:00:00Z");
    assert!(v["started_at"].is_null());
    assert!(v.get("jobs").is_none(), "empty job lists are left out");
    let back: Run = serde_json::from_value(v).unwrap();
    assert_eq!(back, run);
}

#[test]
fn requests_reject_unknown_fields() {
    let t: TriggerRun = serde_json::from_str(r#"{"repo_url":"u","sha":"s"}"#).unwrap();
    assert_eq!(t.git_ref, "");
    let by_ref: TriggerRun = serde_json::from_str(r#"{"repo_url":"u","ref":"main"}"#).unwrap();
    assert_eq!(by_ref.sha, "", "a trigger may name only a branch");
    assert!(serde_json::from_str::<TriggerRun>(r#"{"repo_url":"u","sha":"s","rev":"x"}"#).is_err());
}

#[test]
fn statuses_and_names() {
    assert_eq!("canceling".parse::<JobStatus>(), Ok(JobStatus::Canceling));
    assert_eq!(ReasonCode::Checkout.result(), JobResult::Error);
    assert_eq!(ReasonCode::Expression.result(), JobResult::Failure);
    assert_eq!(ReasonCode::Dependency.result(), JobResult::Skipped);
    assert_eq!(JobResult::Error.cel(), "failure");
    let r: RerunRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(r.jobs, RerunJobs::Failed);
    let r: RerunRequest = serde_json::from_str(r#"{"jobs":"all"}"#).unwrap();
    assert_eq!(r.jobs, RerunJobs::All);
    assert!("nope".parse::<RunStatus>().is_err());
    assert!(is_valid_name("modern-jenkins") && is_valid_name("app_2.x"));
    for bad in ["", ".git", "-x", "a/b", "a b", "ü"] {
        assert!(!is_valid_name(bad), "{bad}");
    }
    assert_eq!(run_path("o", "p", 4), "/api/v1/orgs/o/projects/p/runs/4");
}

#[test]
fn repo_keys() {
    for url in [
        "https://github.com/acme/app",
        "https://github.com/acme/app.git",
        "https://GitHub.com/Acme/App/",
        "http://user:pw@github.com:443/acme/app",
        "git@github.com:acme/app.git",
        "github.com:acme/app",
        "ssh://git@github.com:22/acme/app.git",
        "git+ssh://git@github.com/acme/app",
    ] {
        assert_eq!(
            repo_key(url).as_deref(),
            Some("github.com/acme/app"),
            "{url}"
        );
    }
    assert_eq!(
        repo_key("https://forge.test/group/sub/app.git").as_deref(),
        Some("forge.test/group/sub/app")
    );
    for url in ["http://[::1]:3000/acme/app", "http://[::1]/acme/app"] {
        assert_eq!(repo_key(url).as_deref(), Some("[::1]/acme/app"), "{url}");
    }
    assert_eq!(
        repo_key("file:///tmp/Repo").as_deref(),
        Some("/tmp/Repo"),
        "file paths keep their case"
    );
    for bad in [
        "",
        "app",
        "/tmp/repo",
        "./x:y",
        "https://github.com",
        "://x/y",
    ] {
        assert_eq!(repo_key(bad), None, "{bad}");
    }
}

#[test]
fn log_names_read_back_and_match_json() {
    for level in [MarkLevel::Error, MarkLevel::Warning, MarkLevel::Notice] {
        assert_eq!(level.as_str().parse::<MarkLevel>(), Ok(level));
        assert_eq!(serde_json::to_value(level).unwrap(), level.as_str());
    }
    for kind in [GroupKind::Setup, GroupKind::Step, GroupKind::Group] {
        assert_eq!(kind.as_str().parse::<GroupKind>(), Ok(kind));
        assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
    }
    assert_eq!(
        "fatal".parse::<MarkLevel>(),
        Err("log mark level \"fatal\"".to_string())
    );
    assert_eq!(
        "tab".parse::<GroupKind>(),
        Err("log group kind \"tab\"".to_string())
    );
}
