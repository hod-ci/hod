//! OOM kills in a job's containers with real Docker
//! ([`JobEnv::oom_kills`]). Skipped when Docker isn't available, unless
//! `HOD_REQUIRE_DOCKER` is set. Each container gets a small memory limit,
//! so only it runs out: the machine-wide OOM killer is counted the same way
//! (`oom_kill`), but isn't something to set off in a test.

#![allow(clippy::unwrap_used)]

use std::process::Command;
use std::time::Duration;

use hod_executor::{
    Docker, Executor, Exit, JobEnv, JobSpec, OomKill, OomPlace, ServiceSpec, StepSpec,
};

const IMAGE: &str = "alpine:3.22";

/// Allocates until the kernel kills it, then exits 101, as cargo does when
/// one of its rustc is killed.
const HOG: &str = "tail /dev/zero; exit 101";

fn spec(name: &str, services: Vec<ServiceSpec>) -> JobSpec {
    let ws = std::env::temp_dir().join(format!("hod-oom-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&ws).unwrap();
    JobSpec {
        name: format!("hod-oom-test-{name}-{}", std::process::id()),
        image: IMAGE.into(),
        workspace: ws,
        services,
        ..Default::default()
    }
}

fn run(env: &mut Box<dyn JobEnv>, script: &str) -> Exit {
    let step = StepSpec {
        script: script.into(),
        ..Default::default()
    };
    env.run(&step, &mut |_| {}).unwrap()
}

/// Gives `container` a 32 MiB limit, without swap.
fn limit(container: &str) {
    let ok = Command::new("docker")
        .args([
            "update",
            "--memory",
            "32m",
            "--memory-swap",
            "32m",
            container,
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
}

#[test]
fn a_process_killed_in_the_job_container_is_reported_once() {
    if !Docker::available_for_tests() {
        return;
    }
    let job = spec("job", Vec::new());
    let mut env = Docker::new().start(&job, &mut |_| {}).unwrap();
    assert_eq!(run(&mut env, "exit 1"), Exit::code(1));
    assert_eq!(env.oom_kills(), Vec::new(), "a plain failure");
    limit(&job.name);
    // The kernel may pick the step's shell, or the shell as well.
    assert_ne!(run(&mut env, HOG).code, 0);
    let kills = env.oom_kills();
    env.finish();
    let _ = std::fs::remove_dir_all(&job.workspace);
    assert_eq!(kills.len(), 1, "{kills:?}");
    let kill = &kills[0];
    assert_eq!(kill.place, OomPlace::Job);
    assert!(
        kill.processes >= 1 && !kill.at_least && kill.limit,
        "{kill:?}"
    );
    let shown = OomKill {
        processes: 1,
        ..kill.clone()
    };
    assert_eq!(
        shown.to_string(),
        "the kernel killed 1 process in the job's container because it reached a memory limit"
    );
}

#[test]
fn a_process_killed_in_a_service_is_reported_with_its_name() {
    if !Docker::available_for_tests() {
        return;
    }
    let svc = ServiceSpec {
        name: "cache".into(),
        image: IMAGE.into(),
        command: vec![
            "sh".into(),
            "-c".into(),
            "while :; do sleep 3600 & wait; done".into(),
        ],
        ready_timeout: Duration::from_secs(60),
        ..Default::default()
    };
    let job = spec("svc", vec![svc]);
    let mut env = Docker::new().start(&job, &mut |_| {}).unwrap();
    let container = format!("{}-svc-cache", job.name);
    limit(&container);
    let hog = Command::new("docker")
        .args(["exec", &container, "sh", "-c", HOG])
        .output()
        .unwrap();
    assert_eq!(hog.status.code(), Some(101));
    let kills = env.oom_kills();
    assert_eq!(env.oom_kills(), Vec::new(), "each kill is reported once");
    env.finish();
    let _ = std::fs::remove_dir_all(&job.workspace);
    assert_eq!(
        kills,
        vec![OomKill {
            place: OomPlace::Service("cache".into()),
            processes: 1,
            at_least: false,
            limit: true,
        }]
    );
}
