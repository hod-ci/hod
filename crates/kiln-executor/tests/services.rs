//! Service containers with real Docker. Skipped when Docker isn't
//! available, unless `KILN_REQUIRE_DOCKER` is set.

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kiln_executor::{
    Docker, Executor, Exit, JobEnv, JobSpec, ServiceExit, ServiceLog, ServiceSpec, StepSpec,
};

const IMAGE: &str = "alpine:3.22";
const REDIS: &str = "redis:7";

type Lines = Arc<Mutex<Vec<(String, String)>>>;

fn spec(name: &str, services: Vec<ServiceSpec>) -> (JobSpec, Lines) {
    let ws = std::env::temp_dir().join(format!("kiln-svc-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&ws).unwrap();
    let lines: Lines = Arc::default();
    let sink = lines.clone();
    let job = JobSpec {
        name: format!("kiln-svc-test-{name}-{}", std::process::id()),
        image: IMAGE.into(),
        workspace: ws,
        services,
        service_log: ServiceLog(Arc::new(move |s, l| {
            sink.lock().unwrap().push((s.to_string(), l.to_string()))
        })),
        ..Default::default()
    };
    (job, lines)
}

fn service(name: &str, image: &str) -> ServiceSpec {
    ServiceSpec {
        name: name.into(),
        image: image.into(),
        ready_timeout: Duration::from_secs(60),
        ..Default::default()
    }
}

fn run(env: &mut Box<dyn JobEnv>, script: &str) -> (Exit, Vec<String>) {
    let mut lines = Vec::new();
    let step = StepSpec {
        script: script.into(),
        ..Default::default()
    };
    let exit = env.run(&step, &mut |l| lines.push(l.to_string())).unwrap();
    (exit, lines)
}

fn containers_of(job: &str) -> String {
    let out = std::process::Command::new("docker")
        .args(["ps", "--all", "--quiet", "--filter"])
        .arg(format!("label=dev.kiln.job-name={job}"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Redis answers PING at `host`, through busybox nc.
const PING: &str = "printf 'PING\\r\\n' | nc -w 2 $HOST 6379";

#[test]
fn services_answer_at_localhost_and_their_name_and_their_output_is_followed() {
    if !Docker::available_for_tests() {
        return;
    }
    let (job, lines) = spec("reach", vec![service("redis", REDIS)]);
    let mut setup = Vec::new();
    let mut env = Docker::new()
        .start(&job, &mut |l| setup.push(l.to_string()))
        .unwrap();
    assert!(
        setup
            .iter()
            .any(|l| l == "waiting for service redis (port 6379)"),
        "{setup:?}"
    );
    for host in ["localhost", "redis"] {
        let (exit, out) = run(&mut env, &PING.replace("$HOST", host));
        assert_eq!(exit, Exit::code(0), "{host}: {out:?}");
        assert!(out.iter().any(|l| l.contains("PONG")), "{host}: {out:?}");
    }
    assert!(!env.services_identity().is_empty());
    env.finish();
    assert_eq!(containers_of(&job.name), "");
    let lines = lines.lock().unwrap();
    assert!(
        lines
            .iter()
            .any(|(s, l)| s == "redis" && l.contains("Ready to accept connections")),
        "{lines:?}"
    );
}

#[test]
fn a_service_that_never_gets_ready_fails_the_start_and_shows_its_last_lines() {
    if !Docker::available_for_tests() {
        return;
    }
    let mut svc = service("slow", IMAGE);
    svc.command = vec![
        "sh".into(),
        "-c".into(),
        "echo starting up; sleep 300".into(),
    ];
    svc.ready = Some("false".into());
    svc.ready_timeout = Duration::from_secs(2);
    let (job, _) = spec("never", vec![svc]);
    let mut setup = Vec::new();
    let err = Docker::new()
        .start(&job, &mut |l| setup.push(l.to_string()))
        .err()
        .expect("the start fails");
    assert_eq!(
        err.to_string(),
        "service slow wasn't ready after 2s (its ready script)"
    );
    assert!(
        setup.iter().any(|l| l == "  slow| starting up"),
        "{setup:?}"
    );
    assert_eq!(containers_of(&job.name), "");
}

#[test]
fn a_service_that_exits_while_starting_fails_the_start() {
    if !Docker::available_for_tests() {
        return;
    }
    let mut svc = service("crash", IMAGE);
    svc.command = vec!["sh".into(), "-c".into(), "echo bad config; exit 3".into()];
    svc.ready = Some("false".into());
    let (job, _) = spec("crash", vec![svc]);
    let mut setup = Vec::new();
    let err = Docker::new()
        .start(&job, &mut |l| setup.push(l.to_string()))
        .err()
        .expect("the start fails");
    assert_eq!(
        err.to_string(),
        "service crash exited with code 3 before it was ready"
    );
    assert!(
        setup.iter().any(|l| l == "  crash| bad config"),
        "{setup:?}"
    );
}

#[test]
fn services_that_stop_during_the_job_are_reported_once() {
    if !Docker::available_for_tests() {
        return;
    }
    let mut svc = service("brief", IMAGE);
    svc.command = vec!["sh".into(), "-c".into(), "sleep 1; exit 4".into()];
    let (job, _) = spec("brief", vec![svc]);
    let mut setup = Vec::new();
    let mut env = Docker::new()
        .start(&job, &mut |l| setup.push(l.to_string()))
        .unwrap();
    assert!(
        setup.iter().any(|l| l.contains("brief: no ready script")),
        "{setup:?}"
    );
    run(&mut env, "sleep 3");
    assert_eq!(
        env.service_exits(),
        [ServiceExit {
            name: "brief".into(),
            code: 4
        }]
    );
    assert_eq!(env.service_exits(), []);
}

#[test]
fn two_jobs_each_run_a_service_on_the_same_port() {
    if !Docker::available_for_tests() {
        return;
    }
    let docker = Docker::new();
    let (a, _) = spec("same-a", vec![service("redis", REDIS)]);
    let (b, _) = spec("same-b", vec![service("redis", REDIS)]);
    let (mut ea, mut eb) = std::thread::scope(|s| {
        let ta = s.spawn(|| docker.start(&a, &mut |_| {}).unwrap());
        let tb = s.spawn(|| docker.start(&b, &mut |_| {}).unwrap());
        (ta.join().unwrap(), tb.join().unwrap())
    });
    for env in [&mut ea, &mut eb] {
        let (exit, out) = run(env, &PING.replace("$HOST", "redis"));
        assert_eq!(exit, Exit::code(0), "{out:?}");
    }
}

#[test]
fn interrupting_a_job_removes_its_services() {
    if !Docker::available_for_tests() {
        return;
    }
    let docker = Docker::new();
    let (job, _) = spec("interrupt", vec![service("redis", REDIS)]);
    let mut env = docker.start(&job, &mut |_| {}).unwrap();
    assert_ne!(containers_of(&job.name), "");
    docker.interrupt(&job.name);
    assert_eq!(containers_of(&job.name), "");
    env.finish();
}

#[test]
fn services_share_the_namespace_of_a_jobs_docker_daemon() {
    if !Docker::available_for_tests() {
        return;
    }
    let (mut job, _) = spec("dind", vec![service("redis", REDIS)]);
    job.docker = true;
    let mut env = Docker::new().start(&job, &mut |_| {}).unwrap();
    for host in ["localhost", "redis"] {
        let (exit, out) = run(&mut env, &PING.replace("$HOST", host));
        assert_eq!(exit, Exit::code(0), "{host}: {out:?}");
    }
    // The job's daemon still answers on the shared loopback.
    let script = format!(
        "DOCKER_HOST={} docker info --format '{{{{.ServerVersion}}}}'",
        kiln_executor::DOCKER_HOST
    );
    let (exit, out) = run(&mut env, &script);
    assert_eq!(exit, Exit::code(0), "{out:?}");
}

#[test]
fn a_hanging_ready_script_is_cut_off_at_the_ready_timeout() {
    if !Docker::available_for_tests() {
        return;
    }
    let mut svc = service("hang", IMAGE);
    svc.command = vec!["sleep".into(), "300".into()];
    svc.ready = Some("sleep 300".into());
    svc.ready_timeout = Duration::from_secs(2);
    let (job, _) = spec("hang", vec![svc]);
    let start = std::time::Instant::now();
    let err = Docker::new()
        .start(&job, &mut |_| {})
        .err()
        .expect("the start fails");
    assert_eq!(
        err.to_string(),
        "service hang wasn't ready after 2s (its ready script)"
    );
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
}
