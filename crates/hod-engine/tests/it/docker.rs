//! The engine with real containers. Skipped when Docker isn't available,
//! unless `HOD_REQUIRE_DOCKER` is set.

use std::fs;
use std::sync::{Arc, Mutex};

use hod_engine::{
    JobResult, Options, ReasonCode, Reporter, RunEvent, RunReport, Source, StepOutcome, run,
};
use hod_executor::Docker;
use hod_pipeline::ir;

const IMAGE: &str = "alpine:3.22";
/// A small web server, for a port published inside a job's own daemon.
const WEB: &str = "nginx:1.29-alpine";

#[derive(Default)]
struct Collect(Mutex<Vec<(String, String)>>);

impl Reporter for Collect {
    fn report(&self, e: RunEvent) {
        match e {
            RunEvent::Log { job, line, .. } => self.0.lock().unwrap().push((job, line)),
            RunEvent::ServiceLog { job, service, line } => self
                .0
                .lock()
                .unwrap()
                .push((job, format!("service {service}| {line}"))),
            _ => {}
        }
    }
}

fn run_in_docker(
    name: &str,
    pipeline: &str,
    with_git: bool,
) -> Option<(RunReport, Vec<(String, String)>)> {
    run_in_docker_with(name, pipeline, with_git, |_| {})
}

fn run_in_docker_with(
    name: &str,
    pipeline: &str,
    with_git: bool,
    tweak: impl FnOnce(&mut Options),
) -> Option<(RunReport, Vec<(String, String)>)> {
    run_in_docker_files(name, pipeline, with_git, &[], tweak)
}

/// A file in the source: path, contents, executable.
type SourceFile<'a> = (&'a str, &'a str, bool);

fn run_in_docker_files(
    name: &str,
    pipeline: &str,
    with_git: bool,
    files: &[SourceFile<'_>],
    tweak: impl FnOnce(&mut Options),
) -> Option<(RunReport, Vec<(String, String)>)> {
    run_in_docker_source(name, pipeline, with_git, files, &[], tweak)
}

/// [`run_in_docker_files`] with symlinks too: (path, target).
fn run_in_docker_files_with_links(
    name: &str,
    pipeline: &str,
    files: &[SourceFile<'_>],
    links: &[(&str, &str)],
) -> Option<(RunReport, Vec<(String, String)>)> {
    run_in_docker_source(name, pipeline, false, files, links, |_| {})
}

fn run_in_docker_source(
    name: &str,
    pipeline: &str,
    with_git: bool,
    files: &[SourceFile<'_>],
    links: &[(&str, &str)],
    tweak: impl FnOnce(&mut Options),
) -> Option<(RunReport, Vec<(String, String)>)> {
    if !Docker::available_for_tests() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("hod-docker-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/web")).unwrap();
    fs::write(dir.join("src/web/page.txt"), "hello\n").unwrap();
    for (path, contents, executable) in files {
        let p = dir.join("src").join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, contents).unwrap();
        if *executable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    for (path, target) in links {
        let p = dir.join("src").join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &p).unwrap();
    }
    let mut source = Source::from_dir(&dir.join("src")).unwrap();
    if with_git {
        let git = dir.join("fake.git");
        fs::create_dir_all(&git).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        source.git_dir = Some(git);
    }
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let files = hod_pipeline::FsFiles::new(dir.join("src"));
    let p = hod_pipeline::compile_with_files("p.yaml", pipeline, &files, &mut checker)
        .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(source, dir.join("state"));
    // HOD_DOCKER_NETWORK=host, for machines whose bridge network doesn't
    // work, and so `docker: true` jobs reach the test registry their
    // daemon pulls through (dev/start-test-services.sh).
    if let Ok(network) = std::env::var("HOD_DOCKER_NETWORK") {
        opts.docker = Arc::new(Docker::new().with_network(Some(network)));
    }
    tweak(&mut opts);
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
      - run: mkdir -p dist && cp web/page.txt dist/ && echo "$HOD_WORKSPACE"
        files: [dist/]
      - run: echo "$HOD_OUTPUTS" && cut -d. -f1 /etc/alpine-release > "$HOD_OUTPUTS/major"
        outputs: {{major: int}}
  ship:
    needs: [build]
    image: {IMAGE}
    env: {{MAJOR: '${{{{ jobs.build.outputs.major }}}}'}}
    steps:
      - run: cat dist/page.txt && test ! -e /tmp/marker && echo fresh container $MAJOR
"#
    );
    let Some((r, logs)) = run_in_docker("share", &pipeline, false) else {
        return;
    };
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    assert_eq!(
        lines(&logs, "build"),
        [
            "3.22",
            "state",
            "/workspace/web",
            "/workspace",
            "/hod/outputs"
        ]
    );
    assert_eq!(lines(&logs, "ship"), ["hello", "fresh container 3"]);
}

#[test]
fn a_job_image_s_volumes_go_with_its_container() {
    // registry:3 declares VOLUME /var/lib/registry; dev/start-test-services.sh
    // pulls it. Its unnamed volume's name shows in the container's mounts.
    let pipeline = r#"
version: 0
on: [push]
jobs:
  vol:
    image: registry:3
    steps:
      - run: grep -o 'volumes/[0-9a-f]\{64\}/_data' /proc/self/mountinfo | cut -d/ -f2
"#;
    let Some((r, logs)) = run_in_docker("volumes", pipeline, false) else {
        return;
    };
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    let names = lines(&logs, "vol");
    assert!(!names.is_empty(), "{logs:#?}");
    for name in names {
        let inspect = std::process::Command::new("docker")
            .args(["volume", "inspect", &name])
            .output()
            .unwrap();
        assert!(!inspect.status.success(), "volume {name} was left behind");
    }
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
    image: hod.invalid/does-not-exist:never
    steps: [{{run: "true"}}]
  badimage:
    image: Hod/Upper:1
    retry: 3
    allow_failure: true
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
    // A setup problem is an error, which CEL and `hod local run` show as a
    // failure.
    assert_eq!(noimage.result, JobResult::Error);
    assert_eq!(noimage.result.cel(), "failure");
    assert_eq!(noimage.code, Some(ReasonCode::Setup));
    assert!(
        noimage.reason.contains("does-not-exist"),
        "{}",
        noimage.reason
    );
    // An image no runner can pull is the job's fault: a failure that
    // neither retry: nor allow_failure: takes. A registry that doesn't
    // answer (noimage's) stays a setup error.
    let badimage = r.job("badimage").unwrap();
    assert_eq!(badimage.result, JobResult::Failure);
    assert_eq!(badimage.code, Some(ReasonCode::Config));
    assert_eq!(badimage.attempts, 1);
    assert!(!badimage.allowed);
    assert!(
        badimage.reason.contains("invalid reference format"),
        "{}",
        badimage.reason
    );
}

/// Starts jobs as `inner` does, then gives each job container a 32 MiB
/// memory limit without swap, so only it runs out of memory.
struct Limited(Arc<dyn hod_executor::Executor>);

impl hod_executor::Executor for Limited {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn start(
        &self,
        job: &hod_executor::JobSpec,
        log: &mut dyn FnMut(&str),
    ) -> Result<Box<dyn hod_executor::JobEnv>, hod_executor::Error> {
        let env = self.0.start(job, log)?;
        let out = std::process::Command::new("docker")
            .args([
                "update",
                "--memory",
                "32m",
                "--memory-swap",
                "32m",
                &job.name,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(env)
    }

    fn stop_step(&self, name: &str) {
        self.0.stop_step(name);
    }

    fn interrupt(&self, name: &str) {
        self.0.interrupt(name);
    }
}

#[test]
fn a_step_that_runs_out_of_memory_fails_its_job_with_oom_which_when_oom_retries() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  hog:
    image: {IMAGE}
    retry: [{{when: [oom], max: 1}}]
    steps:
      - run: echo before
      - run: tail /dev/zero; exit 101
  plain:
    image: {IMAGE}
    retry: [{{when: [oom], max: 1}}]
    steps: [{{run: exit 3}}]
  timeouts_only:
    image: {IMAGE}
    retry: [{{when: [timeout], max: 1}}]
    steps: [{{run: tail /dev/zero; exit 101}}]
"#
    );
    let Some((r, logs)) = run_in_docker_with("oom", &pipeline, false, |o| {
        o.docker = Arc::new(Limited(o.docker.clone()));
    }) else {
        return;
    };
    let hog = r.job("hog").unwrap();
    assert_eq!(
        (hog.result, hog.code, hog.attempts),
        (JobResult::Failure, Some(ReasonCode::Oom), 2),
        "{hog:#?}"
    );
    // The kernel may pick the step's shell (exit 137) or `tail` (101).
    assert!(
        hog.reason
            .starts_with("step 2 (tail /dev/zero; exit 101) failed with exit code 1")
            && hog.reason.contains(": the kernel killed ")
            && hog.reason.ends_with(
                " in the job's container because it reached a memory limit; use less memory, or raise the limit"
            ),
        "{}",
        hog.reason
    );
    assert!(hog.steps[1].oom.is_some() && hog.steps[0].oom.is_none());
    assert!(
        lines(&logs, "hog")
            .iter()
            .any(|l| l.starts_with("hod: out of memory: the kernel killed")),
        "{:?}",
        lines(&logs, "hog")
    );
    let plain = r.job("plain").unwrap();
    assert_eq!(
        (plain.code, plain.attempts),
        (Some(ReasonCode::Script), 1),
        "a plain failure isn't oom"
    );
    let other = r.job("timeouts_only").unwrap();
    assert_eq!((other.code, other.attempts), (Some(ReasonCode::Oom), 1));
}

#[test]
fn a_container_a_docker_job_starts_that_runs_out_of_memory_fails_it_with_oom() {
    // The job's daemon puts its containers below its own cgroup, whose
    // counters count them too.
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  a:
    image: {IMAGE}
    docker: true
    steps:
      - run: docker run --rm --memory 32m --memory-swap 32m {IMAGE} tail /dev/zero || exit 101
"#
    );
    let Some((r, logs)) = run_in_docker("dind-oom", &pipeline, false) else {
        return;
    };
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Oom), "{a:#?}\n{logs:#?}");
    assert!(
        a.reason.ends_with(
            " in the job's Docker daemon or its containers because it reached a memory limit; use less memory, or raise the limit"
        ),
        "{}",
        a.reason
    );
}

/// Docker resources this test process created that are still there.
fn leftovers() -> Vec<String> {
    let own = format!("label=sh.hod.pid={}", std::process::id());
    let mut left = Vec::new();
    for args in [
        vec!["ps", "--all", "--quiet", "--filter", own.as_str()],
        vec!["volume", "ls", "--quiet", "--filter", own.as_str()],
        vec!["network", "ls", "--quiet", "--filter", own.as_str()],
    ] {
        let out = std::process::Command::new("docker")
            .args(&args)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        left.extend(out.split_whitespace().map(|id| format!("{} {id}", args[0])));
    }
    left
}

#[test]
fn docker_jobs_get_their_own_daemon() {
    // What the job starts through its daemon sees the job's workspace and
    // /tmp at the same paths, and publishes ports on the job's 127.0.0.1.
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  a:
    image: {IMAGE}
    docker: true
    steps:
      - run: echo "$DOCKER_HOST" && docker run --rm {IMAGE} echo inner
      - run: echo from-tmp > /tmp/x && docker run --rm -v /tmp:/t {IMAGE} cat /t/x
      - run: |
          docker run -d --name web -p 127.0.0.1::80 -v "$PWD/web:/usr/share/nginx/html:ro" {WEB}
          port=$(docker port web 80 | head -1 | cut -d: -f2)
          for i in $(seq 50); do wget -qO- "http://127.0.0.1:$port/page.txt" && exit 0; sleep 0.2; done
          exit 1
      # The dind image's CLI plugins come with the docker CLI.
      - run: |
          printf 'services:\n  hi:\n    image: {IMAGE}\n    command: echo composed\n' > compose.yaml
          docker compose run --rm hi
  plain:
    image: {IMAGE}
    steps:
      - run: test -z "$DOCKER_HOST" && ! command -v docker && echo no docker
"#
    );
    let Some((r, logs)) = run_in_docker("dind", &pipeline, false) else {
        return;
    };
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    let a = lines(&logs, "a");
    for want in [
        "tcp://127.0.0.1:2375",
        "inner",
        "from-tmp",
        "hello",
        "composed",
    ] {
        assert!(a.iter().any(|l| l == want), "{want:?} missing in {a:#?}");
    }
    // The default daemon image, or the one HOD_DIND_IMAGE names (Hod's
    // own tests: dev/start-test-services.sh).
    let dind = std::env::var("HOD_DIND_IMAGE").unwrap_or_else(|_| hod_executor::DIND_IMAGE.into());
    assert!(
        a.iter()
            .any(|l| l.starts_with(&format!("starting Docker daemon ({dind},"))),
        "{a:#?}"
    );
    assert_eq!(lines(&logs, "plain"), ["no docker"]);
    assert_eq!(leftovers(), Vec::<String>::new());
}

/// Runs `pipeline` in Docker with `src` files and a state directory kept
/// between calls, as `hod local run` does on one machine.
struct Kept {
    dir: std::path::PathBuf,
}

impl Kept {
    fn new(name: &str) -> Option<Kept> {
        if !Docker::available_for_tests() {
            return None;
        }
        let dir = std::env::temp_dir().join(format!("hod-docker-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        Some(Kept { dir })
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.dir.join("src").join(file), text).unwrap();
    }

    fn run(&self, pipeline: &str, use_cache: bool) -> (RunReport, Vec<String>) {
        let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
        let p = hod_pipeline::compile("p.yaml", pipeline, &mut checker)
            .unwrap_or_else(|d| panic!("{d}"));
        let mut opts = Options::new(
            Source::from_dir(&self.dir.join("src")).unwrap(),
            self.dir.join("state"),
        );
        opts.use_cache = use_cache;
        let reporter = Arc::new(Collect::default());
        let ev = ir::Event {
            r#type: "push".into(),
            branch: "main".into(),
            ..Default::default()
        };
        let report = run(&p, &ev, &opts, reporter.clone()).unwrap();
        let logs = lines(&reporter.0.lock().unwrap(), "deps");
        (report, logs)
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn dependency_caches_restore_folders_inside_and_outside_the_workspace() {
    let Some(k) = Kept::new("deps") else { return };
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  deps:
    image: {IMAGE}
    env:
      XC: /opt/xc
    cache:
      - paths: ['${{XC:-$HOME/.x}}', vendor]
        key_files: [lock.txt]
    steps:
      - run: |
          echo "home: $(cat /opt/xc/f 2>/dev/null | tr '\n' ' ')"
          echo "vendor: $(cat vendor/f 2>/dev/null)"
          mkdir -p /opt/xc vendor
          echo "run-$(cat lock.txt)" >> /opt/xc/f
          echo w > vendor/f
          # Read-only, as Go leaves its module cache.
          chmod -R a-w /opt/xc
"#
    );
    let has = |logs: &[String], s: &str| logs.iter().any(|l| l.contains(s));
    k.write("lock.txt", "v1");
    let (r, logs) = k.run(&pipeline, true);
    assert!(r.success(), "{r:#?}");
    assert!(has(&logs, "nothing to restore yet"), "{logs:?}");
    assert!(has(&logs, "home: ") && has(&logs, "vendor: "), "{logs:?}");
    assert!(has(&logs, "saved ("), "{logs:?}");

    // Same key: restored as is, nothing to save.
    let (_, logs) = k.run(&pipeline, true);
    assert!(has(&logs, "home: run-v1 "), "{logs:?}");
    assert!(has(&logs, "vendor: w"), "{logs:?}");
    assert!(has(&logs, ": restored ("), "{logs:?}");
    assert!(!has(&logs, "saved ("), "{logs:?}");

    // A new key starts from the older entry and saves a new one.
    k.write("lock.txt", "v2");
    let (_, logs) = k.run(&pipeline, true);
    assert!(has(&logs, "restored an older entry"), "{logs:?}");
    assert!(has(&logs, "home: run-v1 "), "{logs:?}");
    assert!(has(&logs, "saved ("), "{logs:?}");
    let (_, logs) = k.run(&pipeline, true);
    assert!(has(&logs, "home: run-v1 run-v2 "), "{logs:?}");

    // --no-cache: nothing restored or saved.
    let (_, logs) = k.run(&pipeline, false);
    assert!(has(&logs, "home: ") && !has(&logs, "home: run"), "{logs:?}");
    assert!(!logs.iter().any(|l| l.starts_with("cache ")), "{logs:?}");
}

#[test]
fn a_job_whose_steps_all_hit_the_step_cache_restores_nothing() {
    let Some(k) = Kept::new("deps-cached") else {
        return;
    };
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  deps:
    image: {IMAGE}
    cache:
      - paths: [/opt/big]
        key_files: [lock.txt]
    steps:
      - run: mkdir -p /opt/big && echo x > /opt/big/f && echo ran
        cache:
          inputs: [lock.txt]
"#
    );
    k.write("lock.txt", "v1");
    let (_, logs) = k.run(&pipeline, true);
    assert!(logs.iter().any(|l| l.contains("saved (")), "{logs:?}");
    let (r, logs) = k.run(&pipeline, true);
    assert_eq!(r.job("deps").unwrap().steps[0].outcome, StepOutcome::Cached);
    assert!(
        !logs.iter().any(|l| l.starts_with("cache /opt/big")),
        "{logs:?}"
    );
}

/// Edits the source (a file, and a commit) when job `a` starts, after the
/// run has copied it.
struct EditOnStart {
    src: std::path::PathBuf,
    logs: Collect,
}

impl Reporter for EditOnStart {
    fn report(&self, e: RunEvent) {
        if matches!(&e, RunEvent::JobStarted { job, .. } if job == "a") {
            fs::write(self.src.join("input.txt"), "v2\n").unwrap();
            git(&self.src, &["commit", "--quiet", "-am", "during the run"]);
        }
        self.logs.report(e);
    }
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn jobs_see_the_source_and_git_as_they_were_when_the_run_started() {
    if !Docker::available_for_tests() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("hod-docker-snapshot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "--quiet", "-b", "main"]);
    fs::write(src.join("input.txt"), "v1\n").unwrap();
    git(&src, &["add", "."]);
    git(&src, &["commit", "--quiet", "-m", "first"]);
    let head = git(&src, &["rev-parse", "HEAD"]);

    let steps = "    image: alpine/git:2.49.1\n    steps:\n      - run: cat input.txt && git rev-parse HEAD && git status --porcelain\n";
    let pipeline =
        format!("version: 0\non: [push]\njobs:\n  a:\n{steps}  b:\n    needs: [a]\n{steps}");
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p =
        hod_pipeline::compile("p.yaml", &pipeline, &mut checker).unwrap_or_else(|d| panic!("{d}"));
    let opts = Options::new(Source::from_git(&src).unwrap(), dir.join("state"));
    let reporter = Arc::new(EditOnStart {
        src: src.clone(),
        logs: Collect::default(),
    });
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    };
    let r = run(&p, &ev, &opts, reporter.clone()).unwrap();
    let logs = reporter.logs.0.lock().unwrap().clone();
    assert!(r.success(), "{r:#?}\n{logs:#?}");
    assert_ne!(git(&src, &["rev-parse", "HEAD"]), head, "the edit happened");
    for job in ["a", "b"] {
        assert_eq!(lines(&logs, job), ["v1", head.as_str()], "{job}");
    }
    assert!(!r.dir.join("source").exists(), "the copy is removed");
    assert!(!r.dir.join("git").exists(), "the copy is removed");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fail_fast_stops_a_running_container() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  t:
    image: {IMAGE}
    matrix: {{x: [a, b]}}
    fail_fast: true
    env: {{X: '${{{{ matrix.x }}}}'}}
    steps:
      - run: 'if [ "$X" = a ]; then sleep 1; exit 1; fi; sleep 60'
"#
    );
    let start = std::time::Instant::now();
    let Some((r, _)) = run_in_docker("fail-fast", &pipeline, false) else {
        return;
    };
    assert_eq!(r.job("t (a)").unwrap().result, JobResult::Failure);
    let b = r.job("t (b)").unwrap();
    assert_eq!(b.result, JobResult::Cancelled, "{b:#?}");
    assert_eq!(b.reason, "fail_fast: t (a) failed");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(40),
        "the sleeping step was interrupted"
    );
}

#[test]
fn timeouts_stop_steps_and_jobs_in_containers() {
    // The step times out but is allowed to fail, so the next step runs in
    // the same container; its background child is stopped with it.
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  step:
    image: {IMAGE}
    steps:
      - run: 'sleep 60 & sleep 60'
        timeout: 1s
        allow_failure: true
      - run: '! pgrep -f "sleep [6]0"'
  job:
    image: {IMAGE}
    timeout: 2s
    steps:
      - run: sleep 60
"#
    );
    let start = std::time::Instant::now();
    let Some((r, _)) = run_in_docker("timeouts", &pipeline, false) else {
        return;
    };
    let step = r.job("step").unwrap();
    assert_eq!(step.result, JobResult::Success, "{step:#?}");
    assert_eq!(step.steps[0].outcome, StepOutcome::TimedOut);
    assert!(step.steps[0].allowed);
    let job = r.job("job").unwrap();
    assert_eq!(job.result, JobResult::TimedOut, "{job:#?}");
    assert_eq!(job.reason, "the job ran out of time (2s)");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(40),
        "the sleeping steps were stopped"
    );
}

#[test]
fn services_run_beside_jobs() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  ok:
    image: {IMAGE}
    services:
      redis: redis:7
    steps:
      - run: for h in localhost redis; do printf 'PING\r\n' | nc -w 2 $h 6379; done
  crash:
    image: {IMAGE}
    services:
      db:
        image: {IMAGE}
        command: [sh, -c, "echo bad config; exit 3"]
        ready: "false"
    steps: [{{run: "true"}}]
  brief:
    image: {IMAGE}
    services:
      brief:
        image: {IMAGE}
        command: [sh, -c, "sleep 1; exit 4"]
    steps:
      - run: sleep 3
"#
    );
    let Some((r, logs)) = run_in_docker("services", &pipeline, false) else {
        return;
    };
    assert!(
        r.job("ok").unwrap().result == JobResult::Success,
        "{r:#?}\n{logs:#?}"
    );
    let ok = lines(&logs, "ok");
    assert_eq!(
        ok.iter().filter(|l| l.contains("PONG")).count(),
        2,
        "{ok:#?}"
    );
    assert!(
        ok.iter().any(|l| l.starts_with("service redis| ")),
        "{ok:#?}"
    );
    let crash = r.job("crash").unwrap();
    assert_eq!(crash.code, Some(ReasonCode::Setup));
    assert_eq!(
        crash.reason,
        "service db exited with code 3 before it was ready"
    );
    assert!(lines(&logs, "crash").contains(&"  db| bad config".to_string()));
    assert!(r.job("brief").unwrap().result == JobResult::Success);
    assert!(
        lines(&logs, "brief").contains(&"hod: service brief exited with code 4".to_string()),
        "{logs:#?}"
    );
}

#[test]
fn secrets_are_files_on_a_tmpfs_for_the_granted_step_only() {
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  deploy:
    image: {IMAGE}
    steps:
      - run: test -d "$HOD_SECRETS" && test -z "$(ls -A "$HOD_SECRETS")" && test -z "${{DOCKER_PASSWORD:-}}" && echo before
      - run: |
          echo "$HOD_SECRETS $(stat -c '%a' "$HOD_SECRETS/HOD_T_KEY") $(grep " $HOD_SECRETS " /proc/mounts | cut -d' ' -f3)"
          echo "file $(cat "$HOD_SECRETS/HOD_T_KEY")"
          echo "env $DOCKER_PASSWORD"
          echo "len ${{#HOD_T_MULTI}}"
          printf '%s' "$HOD_T_MULTI"
        secrets:
          - {{ name: HOD_T_KEY, env: DOCKER_PASSWORD }}
          - {{ name: HOD_T_MULTI_VALUE, env: HOD_T_MULTI }}
      - run: test -z "$(ls -A "$HOD_SECRETS")" && test -z "${{DOCKER_PASSWORD:-}}" && echo after
"#
    );
    let Some((r, logs)) = run_in_docker_with("secrets", &pipeline, false, |o| {
        for (k, v) in [
            ("HOD_T_KEY", "s3cret-value"),
            ("HOD_T_MULTI_VALUE", "line-one\nline-two\n"),
        ] {
            o.secrets
                .insert(k.into(), secrecy::SecretString::from(v.to_string()));
        }
    }) else {
        return;
    };
    let lines = lines(&logs, "deploy");
    assert!(r.success(), "{r:#?} {lines:?}");
    assert_eq!(
        lines,
        [
            "before",
            "/run/hod/secrets 400 tmpfs",
            "file ***",
            // DOCKER_PASSWORD reached the step, not the docker CLI.
            "env ***",
            // Trailing newlines are kept.
            "len 18",
            "***",
            "***",
            "after"
        ]
    );
}

#[test]
fn a_secret_never_shows_however_the_job_prints_it() {
    // The value needs escaping in JSON and URLs: `s3cret "val"/1234`.
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  leak:
    image: {IMAGE}
    services:
      chatty:
        image: {IMAGE}
        command: [sh, -c, 'echo "service s3cret \"val\"/1234"; sleep 600']
    steps:
      - name: start server
        run: sleep 600 >/dev/null 2>&1 &
      - name: deploy
        run: |
          v=$(cat "$HOD_SECRETS/HOD_T_KEY")
          echo "plain $v"
          V="$v" sh -c 'sleep 0.2; echo "background $V"' &
          wait $!
          printf 'auth %s\n' "$(printf 'bot:%s' "$v" | base64)"
          echo 'url s3cret%20%22val%22%2F1234'
          echo 'json {{"pw":"s3cret \"val\"/1234"}}'
          printf 'split s3cr'; sleep 0.3; printf 'et "val"/1234 end\n'
          sleep 1
        secrets: [HOD_T_KEY]
"#
    );
    let Some((r, logs)) = run_in_docker_with("mask-forms", &pipeline, false, |o| {
        o.secrets.insert(
            "HOD_T_KEY".into(),
            secrecy::SecretString::from("s3cret \"val\"/1234".to_string()),
        );
    }) else {
        return;
    };
    let lines = lines(&logs, "leak");
    assert!(r.success(), "{r:#?} {lines:#?}");
    for prefix in [
        "plain",
        "background",
        "auth",
        "url",
        "json",
        "split",
        "service chatty| service",
    ] {
        let line = lines
            .iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix} line: {lines:#?}"));
        assert!(line.contains("***"), "{line}");
    }
    let all = lines.join("\n");
    for form in ["s3cret", "1234", "czNjcmV0"] {
        assert!(!all.contains(form), "{form} shows: {all}");
    }
    // The step that left a process running is named before the granted step.
    let warning = lines
        .iter()
        .find(|l| l.starts_with("hod: warning: processes earlier steps left running"))
        .unwrap_or_else(|| panic!("no warning: {lines:#?}"));
    assert!(
        warning.contains("(HOD_T_KEY): step \"start server\": sleep"),
        "{warning}"
    );
}

/// In a container, a `runs: job` component is mounted read-only, and its
/// PATH exports go in front of the image's PATH.
#[test]
fn a_job_component_runs_read_only_in_the_job_container() {
    let manifest = "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\nexports: {path: true}\n";
    let script = "touch \"$HOD_COMPONENT_DIR/new\" 2>/dev/null && echo writable || echo read-only\nmkdir -p /opt/x/bin && printf '#!/bin/sh\\necho from x\\n' >/opt/x/bin/xtool && chmod +x /opt/x/bin/xtool\necho '{\"path\":\"/opt/x/bin\"}' >>\"$HOD_EXPORTS\"\n";
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    steps:\n      - uses: ./.hod/components/x\n      - run: xtool && echo \"$PATH\"\n"
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-job",
        &pipeline,
        false,
        &[
            (".hod/components/x/component.yaml", manifest, false),
            (".hod/components/x/run.sh", script, false),
        ],
        |_| {},
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "read-only"), "{out:?}");
    assert!(out.iter().any(|l| l == "from x"), "{out:?}");
    assert!(
        out.iter()
            .any(|l| l.starts_with("/opt/x/bin:") && l.contains("/usr/bin")),
        "{out:?}"
    );
}

/// A `runs: container` component runs in a container of its own, as the
/// job's step user, in the job's network (so services resolve), with its
/// secret, and its outputs reach later steps.
#[test]
fn a_container_component_runs_in_its_own_container() {
    let manifest = format!(
        "name: c\nimage: {IMAGE}\nentrypoint: run.sh\nshell: sh\ninputs: {{who: string}}\noutputs: {{greeting: string}}\nneeds: {{secrets: [TOKEN]}}\n"
    );
    let script = "echo \"uid=$(id -u) token=$(cat \"$HOD_SECRETS/TOKEN\" | wc -c)\"\nwget -qO- http://web/ | head -c 15; echo\nps -o comm | grep -c sleep >\"$HOD_WORKSPACE/sleepers\" || true\nprintf 'hello %s' \"$HOD_INPUT_WHO\" >\"$HOD_OUTPUTS/greeting\"\n";
    let pipeline = format!(
        r#"version: 0
on: [push]
jobs:
  a:
    image: {IMAGE}
    services:
      web: {WEB}
    steps:
      - run: echo "job uid=$(id -u)"; sleep 300 &
      - id: c
        uses: ./.hod/components/c
        with: {{who: you}}
        secrets: [TOKEN]
      - run: echo "said $G"
        env: {{G: '${{{{ steps.c.outputs.greeting }}}}'}}
"#
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-container",
        &pipeline,
        false,
        &[
            (".hod/components/c/component.yaml", &manifest, false),
            (".hod/components/c/run.sh", script, false),
        ],
        |o| {
            o.secrets.insert(
                "TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    let job_uid = out
        .iter()
        .find_map(|l| l.strip_prefix("job uid="))
        .expect("job uid");
    assert!(
        out.iter().any(|l| *l == format!("uid={job_uid} token=16")),
        "{out:?}"
    );
    assert!(
        out.iter().any(|l| l.starts_with("<!DOCTYPE html>")),
        "{out:?}"
    );
    assert!(out.iter().any(|l| l == "said hello you"), "{out:?}");
    // Its container is gone.
    let left = std::process::Command::new("docker")
        .args([
            "ps",
            "--all",
            "--quiet",
            "--filter",
            "name=component-container",
        ])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty(), "{left:?}");
}

/// A `runs: container` component keeps its image's PATH: exported PATH
/// directories are in the job's container. A step granted a sealed secret
/// gets none of the job's env: or earlier exports either, under any `as:`.
#[test]
fn a_container_component_keeps_its_path_and_a_sealed_one_its_env() {
    let x = "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\nexports: {path: true, env: [XV]}\n";
    let x_script = "printf '{\"path\":\"/opt/x/bin\"}\\n{\"env\":\"XV\",\"value\":\"1\"}\\n' >>\"$HOD_EXPORTS\"\n";
    let c = format!(
        "name: c\nimage: {IMAGE}\nentrypoint: run.sh\nshell: sh\ninputs: {{tag: string}}\n"
    );
    let c_script = "echo \"$HOD_INPUT_TAG path=$PATH xv=$XV leak=$LEAK\"\n";
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    env: {{LEAK: x}}\n    steps:\n      - uses: ./.hod/components/x\n      - uses: ./.hod/components/c\n        with: {{tag: plain}}\n      - uses: ./.hod/components/c\n        with: {{tag: sealed}}\n        secrets: [TOKEN]\n      - uses: ./.hod/components/c\n        with: {{tag: renamed}}\n        secrets: [{{name: TOKEN, as: C_TOKEN}}]\n      - run: echo \"after path=$PATH xv=$XV leak=$LEAK\"\n"
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-sealed",
        &pipeline,
        false,
        &[
            (".hod/components/x/component.yaml", x, false),
            (".hod/components/x/run.sh", x_script, false),
            (".hod/components/c/component.yaml", &c, false),
            (".hod/components/c/run.sh", c_script, false),
        ],
        |o| {
            o.secrets.insert(
                "TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
            o.sealed.insert("TOKEN".into());
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    let line = |tag: &str| {
        out.iter()
            .find(|l| l.starts_with(&format!("{tag} path=")))
            .unwrap_or_else(|| panic!("no {tag} line: {out:?}"))
            .clone()
    };
    let plain = line("plain");
    assert!(
        !plain.contains("/opt/x/bin") && plain.contains("/usr/bin"),
        "{plain}"
    );
    assert!(plain.ends_with("xv=1 leak=x"), "{plain}");
    let sealed = line("sealed");
    assert!(
        !sealed.contains("/opt/x/bin") && sealed.contains("/usr/bin"),
        "{sealed}"
    );
    assert!(sealed.ends_with("xv= leak="), "{sealed}");
    // Sealed by the server's name, whatever name the step sees it by.
    let renamed = line("renamed");
    assert!(renamed.ends_with("xv= leak="), "{renamed}");
    let after = line("after");
    assert!(after.contains("path=/opt/x/bin:"), "{after}");
    assert!(after.ends_with("xv=1 leak=x"), "{after}");
}

/// A file a component exports for a secret is in place only while a step
/// granted that secret runs; a file already there comes back after.
#[test]
fn an_exported_credential_file_is_there_only_for_granted_steps() {
    let manifest = "name: auth\nruns: job\nentrypoint: run.sh\nshell: sh\nneeds: {secrets: [TOKEN]}\nexports:\n  files: [{name: rc, path: ~/.testrc, secret: TOKEN}]\n";
    let script =
        "printf 'token=%s\\n' \"$(cat \"$HOD_SECRETS/TOKEN\")\" >\"$HOD_EXPORT_FILES/rc\"\n";
    let pipeline = format!(
        r#"version: 0
on: [push]
jobs:
  a:
    image: {IMAGE}
    steps:
      - run: echo old >~/.testrc
      - uses: ./.hod/components/auth
        secrets: [TOKEN]
      - run: echo "ungranted $(cat ~/.testrc)"
      - run: echo "granted $(stat -c %a ~/.testrc) $(cat ~/.testrc)"
        secrets: [TOKEN]
      - run: echo "after $(cat ~/.testrc)"
"#
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-files",
        &pipeline,
        false,
        &[
            (".hod/components/auth/component.yaml", manifest, false),
            (".hod/components/auth/run.sh", script, false),
        ],
        |o| {
            o.secrets.insert(
                "TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "ungranted old"), "{out:?}");
    assert!(out.iter().any(|l| l.starts_with("granted 600 ")), "{out:?}");
    assert!(
        !out.iter().any(|l| l.contains("token-value")),
        "the token is masked: {out:?}"
    );
    assert!(out.iter().any(|l| l == "after old"), "{out:?}");
}

/// A component granted the server's ORG_TOKEN as its TOKEN exports a file
/// for TOKEN: later steps get it when they're granted ORG_TOKEN, the
/// server's name, under whatever name they see it by.
#[test]
fn an_exported_credential_file_follows_the_servers_name_for_the_secret() {
    let manifest = "name: auth\nruns: job\nentrypoint: run.sh\nshell: sh\nneeds: {secrets: [TOKEN]}\nexports:\n  files: [{name: rc, path: ~/.testrc, secret: TOKEN}]\n";
    let script =
        "printf 'token=%s\\n' \"$(cat \"$HOD_SECRETS/TOKEN\")\" >\"$HOD_EXPORT_FILES/rc\"\n";
    let pipeline = format!(
        r#"version: 0
on: [push]
jobs:
  a:
    image: {IMAGE}
    steps:
      - uses: ./.hod/components/auth
        secrets: [{{name: ORG_TOKEN, as: TOKEN}}]
      - run: echo "ungranted $(cat ~/.testrc 2>/dev/null || echo none)"
      - run: echo "granted $(cat ~/.testrc)" && test -e "$HOD_SECRETS/ORG_TOKEN" && test ! -e "$HOD_SECRETS/TOKEN"
        secrets: [ORG_TOKEN]
      - run: echo "renamed $(cat ~/.testrc)"
        secrets: [{{name: ORG_TOKEN, as: OTHER}}]
"#
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-files-as",
        &pipeline,
        false,
        &[
            (".hod/components/auth/component.yaml", manifest, false),
            (".hod/components/auth/run.sh", script, false),
        ],
        |o| {
            o.secrets.insert(
                "ORG_TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "ungranted none"), "{out:?}");
    assert!(out.iter().any(|l| l == "granted ***"), "{out:?}");
    assert!(out.iter().any(|l| l == "renamed ***"), "{out:?}");
}

/// The same inside a template whose caller maps its TOKEN to ORG_TOKEN: the
/// template's later step, granted TOKEN, gets the file.
#[test]
fn an_exported_credential_file_reaches_a_templates_later_step() {
    let manifest = "name: auth\nruns: job\nentrypoint: run.sh\nshell: sh\nneeds: {secrets: [TOKEN]}\nexports:\n  files: [{name: rc, path: ~/.testrc, secret: TOKEN}]\n";
    let script =
        "printf 'token=%s\\n' \"$(cat \"$HOD_SECRETS/TOKEN\")\" >\"$HOD_EXPORT_FILES/rc\"\n";
    let template = format!(
        r#"name: t
secrets: [TOKEN]
jobs:
  j:
    image: {IMAGE}
    secrets: [TOKEN]
    steps:
      - uses: ./.hod/components/auth
      - run: echo "granted $(cat ~/.testrc)"
"#
    );
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    uses: ./.hod/components/t\n    secrets: {TOKEN: ORG_TOKEN}\n";
    let Some((r, logs)) = run_in_docker_files(
        "component-files-template",
        pipeline,
        false,
        &[
            (".hod/components/auth/component.yaml", manifest, false),
            (".hod/components/auth/run.sh", script, false),
            (".hod/components/t/component.yaml", template.as_str(), false),
        ],
        |o| {
            o.secrets.insert(
                "ORG_TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a/j");
    assert!(r.success(), "{r:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "granted ***"), "{out:?}");
}

/// An exported file that is a link fails the step: it's read as the step
/// user, and a link isn't followed, so root's files stay out of it.
#[test]
fn an_exported_file_that_is_a_link_fails() {
    let manifest = "name: auth\nruns: job\nentrypoint: run.sh\nshell: sh\nneeds: {secrets: [TOKEN]}\nexports:\n  files: [{name: rc, path: ~/.testrc, secret: TOKEN}]\n";
    let script = "ln -s /etc/shadow \"$HOD_EXPORT_FILES/rc\"\n";
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    steps:\n      - uses: ./.hod/components/auth\n        secrets: [TOKEN]\n"
    );
    let Some((r, logs)) = run_in_docker_files(
        "component-file-link",
        &pipeline,
        false,
        &[
            (".hod/components/auth/component.yaml", manifest, false),
            (".hod/components/auth/run.sh", script, false),
        ],
        |o| {
            o.secrets.insert(
                "TOKEN".into(),
                secrecy::SecretString::from("token-value-1234".to_string()),
            );
        },
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(!r.success(), "{out:?}");
    assert!(
        format!("{r:?}\n{out:?}").contains("rc is a link"),
        "{r:#?}\n{out:?}"
    );
    assert!(!out.iter().any(|l| l.starts_with("root:")), "{out:?}");
}

/// A timeout stops only the running step when the job has posts: the
/// container stays, and the post runs in it.
#[test]
fn a_post_runs_in_the_container_after_a_timeout() {
    let manifest =
        "name: p\nruns: job\nentrypoint: run.sh\nshell: sh\npost: {entrypoint: post.sh}\n";
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    timeout: 3s\n    steps:\n      - uses: ./.hod/components/p\n      - run: sleep 60\n"
    );
    let started = std::time::Instant::now();
    let Some((r, logs)) = run_in_docker_files(
        "component-post",
        &pipeline,
        false,
        &[
            (".hod/components/p/component.yaml", manifest, false),
            (".hod/components/p/run.sh", "echo made >/tmp/made\n", false),
            (
                ".hod/components/p/post.sh",
                "echo \"post $HOD_JOB_STATUS $(cat /tmp/made)\"\n",
                false,
            ),
        ],
        |_| {},
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::TimedOut, "{a:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "post cancelled made"), "{out:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(40));
}

/// In a container only the component is mounted: a link to a file
/// elsewhere in the repository is copied in, so it still works there.
#[test]
fn a_component_link_into_the_repository_works_in_a_container() {
    let manifest = "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\n";
    let pipeline = format!(
        "version: 0\non: [push]\njobs:\n  a:\n    image: {IMAGE}\n    steps:\n      - uses: ./.hod/components/x\n"
    );
    let Some((r, logs)) = run_in_docker_files_with_links(
        "component-links",
        &pipeline,
        &[
            (".hod/components/x/component.yaml", manifest, false),
            ("scripts/common.sh", "echo from common\n", false),
        ],
        &[(".hod/components/x/run.sh", "../../../scripts/common.sh")],
    ) else {
        return;
    };
    let out = lines(&logs, "a");
    assert!(r.success(), "{r:#?}\n{out:?}");
    assert!(out.iter().any(|l| l == "from common"), "{out:?}");
}

/// A gateway guard for tests: nftables in its own namespace, forwarding
/// only to the addresses in its `allow` input, with the route phase.
const TEST_GUARD: &str = "hod-test-guard:1";

const TEST_GUARD_SH: &str = r#"#!/bin/sh
set -eu
if [ "${HOD_GUARD_PHASE:-}" = route ]; then
  exec ip route replace default via "$HOD_GUARD_GATEWAY"
fi
out=$(ip route show default | awk '{print $5; exit}')
cat >/tmp/rules.nft <<RULES
table ip g {
  set ok { type ipv4_addr; }
  chain nat_out { type nat hook postrouting priority 100; oifname "$out" masquerade; }
  chain filt {
    type filter hook forward priority 0; policy drop;
    ct state established,related accept
    ip daddr @ok accept
  }
}
RULES
nft -f /tmp/rules.nft
for ip in $(tr -d '[]" ' <"$HOD_INPUTS/allow" | tr ',' ' '); do
  nft add element ip g ok "{ $ip }"
done
echo '{"mode":"block"}' >"$HOD_GUARD_DIR/report.jsonl"
echo "{\"t_ms\":$(date +%s)000,\"proto\":\"tcp\",\"ip\":\"10.9.9.9\",\"port\":80,\"verdict\":\"blocked\"}" >>"$HOD_GUARD_DIR/report.jsonl"
touch "$HOD_GUARD_DIR/ready"
trap 'exit 0' TERM
while :; do sleep 3600 & wait; done
"#;

const TEST_GUARD_YAML: &str = r#"name: test-guard
runs: container
image: hod-test-guard:1
entrypoint: /guard.sh
lifetime: job
inputs: {allow: {type: list(string), default: []}}
needs: {gateway: true}
"#;

fn docker_cmd(args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Builds [`TEST_GUARD`] once per machine.
fn build_test_guard() {
    if !docker_cmd(&["images", "-q", TEST_GUARD]).is_empty() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("hod-test-guard-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("guard.sh"), TEST_GUARD_SH).unwrap();
    fs::write(
        dir.join("Dockerfile"),
        "FROM alpine:3.22\nRUN apk add --no-cache nftables iproute2\nCOPY --chmod=755 guard.sh /guard.sh\n",
    )
    .unwrap();
    let mut args = vec!["build", "--quiet", "--tag", TEST_GUARD];
    // As the other tests: bridge networking may not work here.
    if std::env::var("HOD_DOCKER_NETWORK").as_deref() == Ok("host") {
        args.extend(["--network", "host"]);
    }
    let d = dir.display().to_string();
    args.push(&d);
    docker_cmd(&args);
    let _ = fs::remove_dir_all(&dir);
}

/// A job behind a gateway guard reaches only what it allows, also from a
/// privileged container started through its own daemon that flushes the
/// rules in the job's namespace and tries again: the rules are in the
/// guard's namespace. The guard's report comes back.
#[test]
fn a_gateway_guard_is_the_jobs_only_way_out() {
    if !Docker::available_for_tests() {
        return;
    }
    build_test_guard();
    let pid = std::process::id();
    let net = format!("hod-gw-test-{pid}");
    let _ = std::process::Command::new("docker")
        .args(["network", "rm", &net])
        .output();
    docker_cmd(&["network", "create", &net]);
    let mut web = Vec::new();
    for name in ["allowed", "blocked"] {
        let c = format!("hod-gw-{name}-{pid}");
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &c])
            .output();
        docker_cmd(&["run", "-d", "--name", &c, "--network", &net, WEB]);
        let ip = docker_cmd(&[
            "inspect",
            "--format",
            &format!("{{{{(index .NetworkSettings.Networks \"{net}\").IPAddress}}}}"),
            &c,
        ]);
        web.push((c, ip));
    }
    let (a, b) = (web[0].1.clone(), web[1].1.clone());
    let dir = std::env::temp_dir().join(format!("hod-docker-gateway-{pid}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/.hod/components/guard")).unwrap();
    fs::write(
        dir.join("src/.hod/components/guard/component.yaml"),
        TEST_GUARD_YAML,
    )
    .unwrap();
    docker_cmd(&[
        "save",
        "-o",
        &dir.join("src/guard.tar").display().to_string(),
        TEST_GUARD,
    ]);
    let guard =
        format!("    guards: [{{uses: ./.hod/components/guard, with: {{allow: [\"{a}\"]}}}}]\n");
    let pipeline = format!(
        r#"version: 0
on: [push]
jobs:
  plain:
    image: {IMAGE}
{guard}    steps:
      - run: wget -q -T 5 -O /dev/null http://{a}/ && echo reached-allowed
      - run: if wget -q -T 5 -O /dev/null http://{b}/; then echo reached-blocked; exit 1; fi; echo stopped-blocked
  dind:
    image: {IMAGE}
    docker: true
{guard}    steps:
      - run: docker load -q -i guard.tar
      - run: docker run --rm {TEST_GUARD} wget -q -T 5 -O /dev/null http://{a}/ && echo inner-reached-allowed
      - run: |
          docker run --rm --privileged --network host {TEST_GUARD} sh -c 'nft flush ruleset; if wget -q -T 5 -O /dev/null http://{b}/; then echo bypassed; exit 1; fi; echo still-blocked'
"#
    );
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let files = hod_pipeline::FsFiles::new(dir.join("src"));
    let p = hod_pipeline::compile_with_files("p.yaml", &pipeline, &files, &mut checker)
        .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(
        Source::from_dir(&dir.join("src")).unwrap(),
        dir.join("state"),
    );
    opts.docker = Arc::new(Docker::new().with_network(Some(net.clone())));
    let reporter = Arc::new(Collect::default());
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    };
    let report = run(&p, &ev, &opts, reporter.clone()).unwrap();
    let logs = reporter.0.lock().unwrap().clone();
    for (c, _) in &web {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", c])
            .output();
    }
    let _ = std::process::Command::new("docker")
        .args(["network", "rm", &net])
        .output();
    let _ = fs::remove_dir_all(&dir);

    let plain = lines(&logs, "plain");
    let dind = lines(&logs, "dind");
    assert!(report.success(), "{report:#?}\n{plain:?}\n{dind:?}");
    assert!(plain.iter().any(|l| l == "reached-allowed"), "{plain:?}");
    assert!(plain.iter().any(|l| l == "stopped-blocked"), "{plain:?}");
    assert!(
        dind.iter().any(|l| l == "inner-reached-allowed"),
        "{dind:?}"
    );
    assert!(dind.iter().any(|l| l == "still-blocked"), "{dind:?}");
    let g = report.job("plain").unwrap().guard.clone().unwrap();
    assert_eq!(
        (g.origin.as_str(), g.mode.as_str()),
        ("./.hod/components/guard", "block")
    );
    assert_eq!(g.hosts.len(), 1, "{g:?}");
    assert_eq!(g.hosts[0].address, "10.9.9.9");
}

/// A guard on the host executor fails the job before anything starts.
#[test]
fn a_guard_on_the_host_fails_the_job_first() {
    let dir = std::env::temp_dir().join(format!("hod-host-guard-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/.hod/components/guard")).unwrap();
    fs::write(
        dir.join("src/.hod/components/guard/component.yaml"),
        TEST_GUARD_YAML,
    )
    .unwrap();
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    guards: [{uses: ./.hod/components/guard}]\n    steps: [{run: touch ran}]\n";
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let files = hod_pipeline::FsFiles::new(dir.join("src"));
    let p = hod_pipeline::compile_with_files("p.yaml", pipeline, &files, &mut checker)
        .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(
        Source::from_dir(&dir.join("src")).unwrap(),
        dir.join("state"),
    );
    opts.docker = Arc::new(hod_executor::Host::new());
    let report = run(
        &p,
        &ir::Event::default(),
        &opts,
        Arc::new(Collect::default()),
    )
    .unwrap();
    let a = report.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Config), "{a:#?}");
    assert!(
        a.reason.contains("guards need a container job"),
        "{}",
        a.reason
    );
    assert!(a.steps.is_empty(), "nothing ran: {a:#?}");
    let _ = fs::remove_dir_all(&dir);
}

/// hod/egress-guard's image, as components/egress-guard/build-image.sh
/// builds it.
const EGRESS_GUARD: &str = "hod-egress-guard:dev";

/// Builds [`EGRESS_GUARD`] if it isn't here yet, without just: the CI test
/// job hasn't got it.
fn build_egress_guard() {
    if !docker_cmd(&["images", "-q", EGRESS_GUARD]).is_empty() {
        return;
    }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../components/egress-guard/build-image.sh");
    let out = std::process::Command::new("sh")
        .arg(&script)
        .arg(EGRESS_GUARD)
        .output()
        .expect("sh");
    assert!(
        out.status.success(),
        "{}: {}",
        script.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The done-when of components C3 for hod/egress-guard, against web
/// servers on a test network (names Docker's DNS resolves for the guard,
/// so no internet): block mode reaches an allowed name and not another,
/// refuses a name that isn't allowed, and another site's Host on an
/// allowed address; so do a `docker: true` job's containers; audit mode
/// lets everything through and lists it.
#[test]
fn the_egress_guard_blocks_and_audits() {
    if !Docker::available_for_tests() {
        return;
    }
    build_egress_guard();
    let pid = std::process::id();
    let net = format!("hod-egress-test-{pid}");
    let _ = std::process::Command::new("docker")
        .args(["network", "rm", &net])
        .output();
    docker_cmd(&["network", "create", &net]);
    let mut web = Vec::new();
    for aliases in [
        &["allowed.test"][..],
        &["blocked.test"],
        &["shared-a.test", "shared-b.test"],
    ] {
        let c = format!("hod-egress-{}-{pid}", aliases[0].replace('.', "-"));
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &c])
            .output();
        let mut args = vec!["run", "-d", "--name", &c, "--network", &net];
        for a in aliases {
            args.extend(["--network-alias", a]);
        }
        args.push(WEB);
        docker_cmd(&args);
        web.push(c);
    }
    let dir = std::env::temp_dir().join(format!("hod-docker-egress-{pid}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/.hod/components/egress")).unwrap();
    let manifest = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../components/egress-guard/component.yaml"),
    )
    .unwrap();
    let manifest: String = manifest
        .lines()
        .map(|l| {
            if l.starts_with("image:") {
                format!("image: {EGRESS_GUARD}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        dir.join("src/.hod/components/egress/component.yaml"),
        manifest,
    )
    .unwrap();
    docker_cmd(&[
        "save",
        "-o",
        &dir.join("src/guard.tar").display().to_string(),
        EGRESS_GUARD,
    ]);
    let block = "    guards: [{uses: ./.hod/components/egress, with: {mode: block, allow: [allowed.test, shared-a.test]}}]\n";
    // The block job's allow: leaves allowed.test out: a component's
    // network: names it through its url input (`inputs.url`).
    let block_job = "    guards: [{uses: ./.hod/components/egress, with: {mode: block, allow: [shared-a.test]}}]\n";
    fs::create_dir_all(dir.join("src/.hod/components/reach")).unwrap();
    fs::write(
        dir.join("src/.hod/components/reach/component.yaml"),
        format!("name: reach\nimage: {IMAGE}\nentrypoint: /bin/true\ninputs: {{url: string}}\nneeds: {{network: [inputs.url]}}\n"),
    )
    .unwrap();
    let get = |url: &str| format!("wget -q -T 5 -O /dev/null {url}");
    let pipeline = format!(
        r#"version: 0
on: [push]
jobs:
  block:
    image: {IMAGE}
{block_job}    steps:
      - uses: ./.hod/components/reach
        with: {{url: "http://allowed.test/"}}
      - run: {} && echo ok-allowed
      - run: if {}; then exit 1; fi; echo no-blocked
      - run: |
          if wget -q -T 5 -O /dev/null --header 'Host: shared-b.test' http://shared-a.test/; then exit 1; fi; echo no-shared
      - run: if nslookup data.evil.test; then exit 1; fi; echo no-exfil
  dind:
    image: {IMAGE}
    docker: true
{block}    steps:
      - run: docker load -q -i guard.tar
      - run: docker run --rm --entrypoint wget {EGRESS_GUARD} -q -T 5 -O /dev/null http://allowed.test/ && echo inner-allowed
      - run: if docker run --rm --entrypoint wget {EGRESS_GUARD} -q -T 5 -O /dev/null http://blocked.test/; then exit 1; fi; echo inner-blocked
  audit:
    image: {IMAGE}
    guards: [{{uses: ./.hod/components/egress}}]
    steps:
      - run: {} && echo audit-reached
"#,
        get("http://allowed.test/"),
        get("http://blocked.test/"),
        get("http://blocked.test/"),
    );
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let files = hod_pipeline::FsFiles::new(dir.join("src"));
    let p = hod_pipeline::compile_with_files("p.yaml", &pipeline, &files, &mut checker)
        .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(
        Source::from_dir(&dir.join("src")).unwrap(),
        dir.join("state"),
    );
    opts.docker = Arc::new(Docker::new().with_network(Some(net.clone())));
    let reporter = Arc::new(Collect::default());
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    };
    let report = run(&p, &ev, &opts, reporter.clone()).unwrap();
    let logs = reporter.0.lock().unwrap().clone();
    for c in &web {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", c])
            .output();
    }
    let _ = std::process::Command::new("docker")
        .args(["network", "rm", &net])
        .output();
    let _ = fs::remove_dir_all(&dir);

    let (b, d, a) = (
        lines(&logs, "block"),
        lines(&logs, "dind"),
        lines(&logs, "audit"),
    );
    assert!(report.success(), "{report:#?}\n{b:?}\n{d:?}\n{a:?}");
    for want in ["ok-allowed", "no-blocked", "no-shared", "no-exfil"] {
        assert!(b.iter().any(|l| l == want), "{want}: {b:?}");
    }
    for want in ["inner-allowed", "inner-blocked"] {
        assert!(d.iter().any(|l| l == want), "{want}: {d:?}");
    }
    assert!(a.iter().any(|l| l == "audit-reached"), "{a:?}");

    let g = report.job("block").unwrap().guard.clone().unwrap();
    assert_eq!(g.mode, "block");
    let seen = |step: u32, name: &str, proto: &str, verdict: &str| {
        g.hosts.iter().any(|h| {
            h.step == step && h.name == name && h.protocol == proto && h.verdict == verdict
        })
    };
    // Step 1 is the component that names allowed.test.
    assert!(seen(2, "allowed.test", "tcp", "allowed"), "{g:#?}");
    assert!(seen(3, "blocked.test", "dns", "blocked"), "{g:#?}");
    assert!(seen(4, "shared-b.test", "tcp", "blocked"), "{g:#?}");
    assert!(seen(5, "data.evil.test", "dns", "blocked"), "{g:#?}");
    let g = report.job("audit").unwrap().guard.clone().unwrap();
    assert_eq!(g.mode, "audit");
    assert!(
        g.hosts
            .iter()
            .any(|h| h.step == 1 && h.name == "blocked.test" && h.verdict == "allowed"),
        "{g:#?}"
    );
}

/// A container makes links in its bind mounts to paths on the runner's
/// host: the engine, which runs on the host, never follows them out
/// (bug sweep 2026-11-29, #1).
#[test]
fn links_a_container_makes_never_reach_the_host() {
    let host = std::env::temp_dir().join(format!("hod-docker-host-secret-{}", std::process::id()));
    fs::write(&host, "host secret").unwrap();
    let path = host.to_str().unwrap();
    let pipeline = format!(
        r#"
version: 0
on: [push]
jobs:
  output:
    image: {IMAGE}
    steps:
      - run: ln -s {path} "$HOD_OUTPUTS/v"
        outputs: {{v: string}}
  files:
    image: {IMAGE}
    steps:
      - run: ln -s / x
        files: [x{path}]
"#
    );
    let Some((r, _)) = run_in_docker("link-escape", &pipeline, false) else {
        let _ = fs::remove_file(&host);
        return;
    };
    let _ = fs::remove_file(&host);
    let output = r.job("output").unwrap();
    assert_eq!(output.code, Some(ReasonCode::BadOutput), "{output:#?}");
    assert!(
        output.reason.contains("outside the job's directory"),
        "{}",
        output.reason
    );
    assert!(output.outputs.is_empty());
    let files = r.job("files").unwrap();
    assert_eq!(files.code, Some(ReasonCode::BadOutput), "{files:#?}");
    assert!(
        files.reason.contains("outside the job's directory"),
        "{}",
        files.reason
    );
}
