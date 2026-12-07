//! Engine semantics, using the host executor in place of Docker so the tests
//! run anywhere and fast. docker.rs covers containers.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::collections::HashMap;
use std::path::Path;

use hod_engine::{
    JobRequest, JobResult, Options, ReasonCode, Reporter, RunEvent, RunReport, Source, StepOutcome,
    Storage, StorageError, copy_entry, run, run_job,
};
use hod_pipeline::ir;

#[derive(Default)]
struct Collect(Mutex<Vec<RunEvent>>);

impl Reporter for Collect {
    fn report(&self, e: RunEvent) {
        self.0.lock().unwrap().push(e);
    }
}

impl Collect {
    fn logs(&self, job: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                RunEvent::Log { job: j, line, .. } if j == job => Some(line.clone()),
                _ => None,
            })
            .collect()
    }

    /// A job's lines, each with whether Hod itself said it.
    fn said(&self, job: &str) -> Vec<(String, bool)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                RunEvent::Log {
                    job: j, line, hod, ..
                } if j == job => Some((line.clone(), *hod)),
                _ => None,
            })
            .collect()
    }
}

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("hod-engine-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/input.txt"), "v1").unwrap();
        Fixture { dir }
    }

    fn src(&self) -> PathBuf {
        self.dir.join("src")
    }

    /// Writes `contents` to `path` in the source, executable or not.
    fn file(&self, path: &str, contents: &str, executable: bool) {
        let p = self.src().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, contents).unwrap();
        if executable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn run(&self, pipeline: &str, tweak: impl FnOnce(&mut Options)) -> (RunReport, Arc<Collect>) {
        let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
        // Components come from the source, as `hod local run` reads them.
        let files = hod_pipeline::FsFiles::new(self.src());
        let p = hod_pipeline::compile_with_files("p.yaml", pipeline, &files, &mut checker)
            .unwrap_or_else(|d| panic!("{d}"));
        let mut opts = Options::new(
            Source::from_dir(&self.src()).unwrap(),
            self.dir.join("state"),
        );
        opts.docker = Arc::new(hod_executor::Host::new());
        tweak(&mut opts);
        let reporter = Arc::new(Collect::default());
        let ev = ir::Event {
            r#type: "push".into(),
            branch: "main".into(),
            r#ref: "refs/heads/main".into(),
            sha: "abc123".into(),
            ..Default::default()
        };
        let report = run(&p, &ev, &opts, reporter.clone()).unwrap();
        (report, reporter)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn result(r: &RunReport, job: &str) -> JobResult {
    r.job(job).unwrap_or_else(|| panic!("no job {job}")).result
}

#[test]
fn outputs_flow_through_needs() {
    let f = Fixture::new("outputs");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  make:
    steps:
      - run: mkdir -p out && echo built-from-$(cat input.txt) > out/artifact.txt
        files: [out/]
  use:
    needs: [make]
    steps:
      - run: cat out/artifact.txt
  independent:
    steps:
      - run: test ! -e out
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(logs.logs("use"), ["built-from-v1"]);
    assert_eq!(
        result(&r, "independent"),
        JobResult::Success,
        "jobs that don't need make don't get its outputs"
    );
    assert!(r.dir.join("files/make/out/artifact.txt").is_file());
    assert!(r.dir.join("logs/use/01.log").is_file());
    assert!(!r.dir.join("work/make").exists(), "workspaces are removed");
}

#[test]
fn failure_skips_dependents_unless_they_read_results() {
    let f = Fixture::new("failure");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: echo first
      - run: exit 3
      - run: echo never
  b:
    needs: [a]
    steps: [{run: echo b}]
  notify:
    needs: [a]
    if: jobs.a.result == "failure"
    steps: [{run: echo "a failed"}]
"#,
        |_| {},
    );
    assert!(!r.success());
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::Failure);
    assert_eq!(a.reason, "step 2 (exit 3) failed with exit code 3");
    assert_eq!(a.code, Some(ReasonCode::Script));
    assert_eq!(
        a.steps[2].outcome,
        StepOutcome::Skipped("step 2 (exit 3) failed".into())
    );
    assert_eq!(logs.logs("a"), ["first"]);
    let b = r.job("b").unwrap();
    assert_eq!(
        (b.result, b.reason.as_str()),
        (JobResult::Skipped, "needs a, which ended with failure")
    );
    assert_eq!(b.code, Some(ReasonCode::Dependency));
    assert_eq!(r.job("notify").unwrap().code, None);
    assert_eq!(result(&r, "notify"), JobResult::Success);
    assert_eq!(logs.logs("notify"), ["a failed"]);
}

#[test]
fn conditions_on_jobs_and_steps() {
    let f = Fixture::new("conditions");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
vars:
  main: event.branch == "main"
jobs:
  skipped:
    if: '!vars.main'
    steps: [{run: "false"}]
  partly:
    steps:
      - run: echo yes
      - run: "false"
        if: event.branch == "dev"
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(r.job("skipped").unwrap().reason, "if: !vars.main is false");
    assert_eq!(r.job("skipped").unwrap().code, Some(ReasonCode::Condition));
    let partly = r.job("partly").unwrap();
    assert_eq!(partly.result, JobResult::Success);
    assert_eq!(
        partly.steps[1].outcome,
        StepOutcome::Skipped("if: event.branch == \"dev\" is false".into())
    );
}

#[test]
fn env_templates_and_hod_variables() {
    let f = Fixture::new("env");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
vars:
  short: event.sha.substring(0, 3)
jobs:
  show:
    env:
      SHA: ${{ vars.short }}
      WHERE: job
    steps:
      - run: echo "$SHA $WHERE $GREETING $CI $HOD_JOB $HOD_EVENT $HOD_REF $HOD_RUN_ATTEMPT [$HOD_BRANCH|$HOD_TAG|$HOD_BASE_BRANCH]"
        env:
          WHERE: step
          GREETING: 'hello ${{ event.branch }}'
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(
        logs.logs("show"),
        ["abc step hello main true show push refs/heads/main 1 [main||]"]
    );
}

#[test]
fn every_builtin_variable_is_set() {
    let f = Fixture::new("builtins");
    // HOD_IDENTITY_TOKEN_FILE is set only in steps granted identity.
    let names = hod_pipeline::BUILTIN_ENV
        .iter()
        .filter(|v| **v != "HOD_IDENTITY_TOKEN_FILE")
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let (r, logs) = f.run(
        &format!(
            r#"
version: 0
on: [push]
jobs:
  show:
    steps:
      - run: for v in {names}; do printenv $v > /dev/null || echo "$v is not set"; done; echo checked
"#
        ),
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(logs.logs("show"), ["checked"]);
}

#[test]
fn step_cache_hits_and_misses() {
    let f = Fixture::new("cache");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  gen:
    steps:
      - run: mkdir -p gen && date +%s%N > gen/stamp && echo ran
        cache:
          inputs: [input.txt]
        files: [gen/]
      - run: test -s gen/stamp
"#;
    let (first, logs1) = f.run(pipeline, |_| {});
    assert!(first.success(), "{first:#?}");
    assert_eq!(
        first.job("gen").unwrap().steps[0].outcome,
        StepOutcome::Success
    );
    assert_eq!(logs1.logs("gen"), ["ran"]);
    let stamp = fs::read_to_string(first.dir.join("files/gen/gen/stamp")).unwrap();

    let (second, logs2) = f.run(pipeline, |_| {});
    assert_eq!(
        second.job("gen").unwrap().steps[0].outcome,
        StepOutcome::Cached
    );
    assert!(
        logs2.logs("gen")[0].starts_with("cache hit"),
        "{:?}",
        logs2.logs("gen")
    );
    let restored = fs::read_to_string(second.dir.join("files/gen/gen/stamp")).unwrap();
    assert_eq!(restored, stamp, "outputs come from the cache");

    let (no_cache, _) = f.run(pipeline, |o| o.use_cache = false);
    assert_eq!(
        no_cache.job("gen").unwrap().steps[0].outcome,
        StepOutcome::Success
    );

    fs::write(f.src().join("input.txt"), "v2").unwrap();
    let (changed, _) = f.run(pipeline, |_| {});
    assert_eq!(
        changed.job("gen").unwrap().steps[0].outcome,
        StepOutcome::Success,
        "a changed input misses"
    );
}

/// A user's `HOD_*` variable is part of the key like any other (bug sweep
/// 2026-11-29, #20): only Hod's own are left out.
#[test]
fn a_user_hod_variable_is_part_of_the_step_cache_key() {
    let f = Fixture::new("cache-env");
    let pipeline = |mode: &str| {
        format!(
            r#"
version: 0
on: [push]
jobs:
  gen:
    env: {{HOD_MODE: {mode}}}
    steps:
      - run: mkdir -p gen && echo $HOD_MODE > gen/mode
        cache:
          inputs: [input.txt]
        files: [gen/]
"#
        )
    };
    let outcome = |mode: &str| {
        let (r, _) = f.run(&pipeline(mode), |_| {});
        assert!(r.success(), "{r:#?}");
        let mode = fs::read_to_string(r.dir.join("files/gen/gen/mode")).unwrap();
        (r.job("gen").unwrap().steps[0].outcome.clone(), mode)
    };
    assert_eq!(outcome("debug"), (StepOutcome::Success, "debug\n".into()));
    assert_eq!(outcome("debug"), (StepOutcome::Cached, "debug\n".into()));
    assert_eq!(
        outcome("release"),
        (StepOutcome::Success, "release\n".into()),
        "another value misses"
    );
}

#[test]
fn missing_output_fails_the_job() {
    let f = Fixture::new("missing");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: 'true'\n        files: [dist/]\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::Failure);
    assert_eq!(a.code, Some(ReasonCode::MissingOutput));
    assert_eq!(
        a.reason,
        "step 1 (true) declares the file \"dist/\", but it doesn't exist"
    );
}

#[test]
fn a_failed_job_keeps_the_files_it_wrote() {
    // Buildkite's artifact_paths: a crash input, a test report.
    let f = Fixture::new("failed-files");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  crash:
    steps:
      - run: mkdir -p out && echo boom > out/crash && exit 3
        files: [out/, report.xml]
      - run: 'true'
        files: [never/]
  soft:
    allow_failure: true
    steps:
      - run: echo partial > soft.txt && exit 1
        files: [soft.txt]
  after:
    needs: [soft]
    steps: [{run: cat soft.txt}]
"#,
        |_| {},
    );
    let crash = r.job("crash").unwrap();
    // How it ended, not a missing file.
    assert_eq!(crash.code, Some(ReasonCode::Script), "{}", crash.reason);
    let kept = r.dir.join("files").join("crash");
    assert_eq!(
        fs::read_to_string(kept.join("out/crash")).unwrap(),
        "boom\n"
    );
    assert!(!kept.join("never").exists());
    assert!(
        logs.logs("crash")
            .iter()
            .any(|l| l.contains("\"report.xml\", but it doesn't exist: not kept")),
        "{:?}",
        logs.logs("crash")
    );
    // An allowed failure reads as a success: the job that needs it runs
    // with its files.
    assert_eq!(result(&r, "after"), JobResult::Success);
    assert_eq!(logs.logs("after"), ["partial"]);
}

#[test]
fn workspaces_are_isolated() {
    let f = Fixture::new("isolated");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  writer:
    steps: [{run: echo changed > input.txt}]
  reader:
    needs: [writer]
    steps: [{run: cat input.txt}]
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(
        logs.logs("reader"),
        ["v1"],
        "only declared outputs pass between jobs"
    );
    assert_eq!(
        fs::read_to_string(f.src().join("input.txt")).unwrap(),
        "v1",
        "the source is never changed"
    );
}

#[test]
fn cancelled_runs_start_nothing() {
    let f = Fixture::new("cancel");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: 'true'}]\n",
        |o| o.cancel.store(true, Ordering::SeqCst),
    );
    assert_eq!(result(&r, "a"), JobResult::Cancelled);
    assert!(!r.success());
}

#[test]
fn bad_dir_is_a_step_error() {
    let f = Fixture::new("dir");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: 'true'\n        dir: nope\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::Failure);
    assert!(
        matches!(&a.steps[0].outcome, StepOutcome::Error(e) if e.contains("doesn't exist")),
        "{a:#?}"
    );
}

#[test]
fn only_runs_selected_jobs_and_their_needs() {
    let f = Fixture::new("only");
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: 'true'}]\n  b:\n    needs: [a]\n    steps: [{run: 'true'}]\n  c:\n    steps: [{run: 'true'}]\n";
    let (r, _) = f.run(pipeline, |o| o.only = Some(vec!["b".into()]));
    let mut names: Vec<&str> = r.jobs.iter().map(|j| j.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn prune_keeps_the_newest_runs() {
    let f = Fixture::new("prune");
    let runs = f.dir.join("state/runs");
    for name in ["100-1-0", "200-1-0", "300-1-0", "junk"] {
        fs::create_dir_all(runs.join(name)).unwrap();
    }
    hod_engine::prune_runs(&f.dir.join("state"), 2);
    let mut left: Vec<String> = fs::read_dir(&runs)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["200-1-0", "300-1-0", "junk"]);
}

#[test]
fn skipped_steps_dont_evaluate_their_env() {
    // On a push, event.pull_request isn't set; the step's if: guards it.
    let f = Fixture::new("guarded-env");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: echo "$BASE"
        if: has(event.pull_request)
        env:
          BASE: ${{ event.pull_request.base_branch }}
      - run: echo "$BASE"
        env:
          BASE: ${{ event.pull_request.base_branch }}
"#,
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert!(
        matches!(a.steps[0].outcome, StepOutcome::Skipped(_)),
        "{a:#?}"
    );
    assert!(
        matches!(&a.steps[1].outcome, StepOutcome::Error(e) if e.contains("check it with has() first")),
        "an unguarded read is that step's error, not the job's setup: {a:#?}"
    );
    assert_eq!(a.result, JobResult::Failure);
}

/// Storage in a temp directory that records every call, standing in for the
/// runner's storage over the pipe. With `fail`, getting and putting
/// outputs fail with it.
struct Recorded {
    root: PathBuf,
    calls: Mutex<Vec<String>>,
    fail: Option<StorageError>,
}

impl Recorded {
    fn call(&self, c: String) {
        self.calls.lock().unwrap().push(c);
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Storage for Recorded {
    fn files(&self, job: &str) -> Result<Option<PathBuf>, StorageError> {
        self.call(format!("files {job}"));
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        let dir = self.root.join("files").join(job);
        Ok(dir.is_dir().then_some(dir))
    }

    fn put_files(&self, job: &str, staged: &Path) -> Result<(), StorageError> {
        self.call(format!("put_files {job}"));
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        Ok(copy_entry(staged, &self.root.join("files").join(job))?)
    }

    fn cache_get(&self, key: &str) -> Result<Option<PathBuf>, StorageError> {
        self.call("cache_get".into());
        let dir = self.root.join("cache").join(key);
        Ok(dir.is_dir().then_some(dir))
    }

    fn cache_put(&self, key: &str, staged: &Path) -> Result<(), StorageError> {
        self.call("cache_put".into());
        Ok(copy_entry(staged, &self.root.join("cache").join(key))?)
    }

    fn deps_get(&self, family: &str, key: &str) -> Result<Option<(PathBuf, bool)>, StorageError> {
        self.call("deps_get".into());
        let dir = self.root.join("deps").join(family);
        let exact = std::fs::read_to_string(dir.join("key")).is_ok_and(|k| k == key);
        Ok(dir
            .join("entry")
            .is_dir()
            .then(|| (dir.join("entry"), exact)))
    }

    fn deps_put(&self, family: &str, key: &str, staged: &Path) -> Result<(), StorageError> {
        self.call("deps_put".into());
        let dir = self.root.join("deps").join(family);
        let _ = std::fs::remove_dir_all(&dir);
        copy_entry(staged, &dir.join("entry"))?;
        Ok(std::fs::write(dir.join("key"), key)?)
    }
}

#[test]
fn run_job_uses_storage_for_outputs_and_the_cache() {
    let f = Fixture::new("run-job");
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p = hod_pipeline::compile(
        "p.yaml",
        r#"
version: 0
on: [push]
jobs:
  make:
    steps:
      - run: mkdir -p out && echo made-from-$(cat input.txt) > out/artifact.txt
        files: [out/]
  use:
    needs: [make]
    steps:
      - run: echo got-$(cat out/artifact.txt)
      - run: mkdir -p gen && echo generated > gen/file && echo ran
        cache:
          inputs: [input.txt]
        files: [gen/]
"#,
        &mut checker,
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(
        Source::from_dir(&f.src()).unwrap(),
        f.dir.join("unused-state"),
    );
    opts.docker = Arc::new(hod_executor::Host::new());
    let ev = ir::Event {
        r#type: "push".into(),
        r#ref: "refs/heads/main".into(),
        sha: "abc123".into(),
        ..Default::default()
    };
    let storage = Arc::new(Recorded {
        root: f.dir.join("storage"),
        calls: Mutex::new(Vec::new()),
        fail: None,
    });
    let job = |name: &str, results: &HashMap<String, ir::JobResult>, n: usize| {
        let reporter = Arc::new(Collect::default());
        let def = p.ir.jobs.iter().find(|j| j.name == name).unwrap();
        let report = run_job(
            JobRequest {
                pipeline: &p,
                event: &ev,
                job: name,
                results,
                needs: &p.concrete_needs(def),
                attempt: 1,
                run_attempt: 2,
                run_id: "r1",
                run_dir: &f.dir.join(format!("job-{n}")),
                opts: &opts,
            },
            storage.clone(),
            reporter.clone(),
        )
        .unwrap();
        (report, reporter)
    };

    let (make, _) = job("make", &HashMap::new(), 1);
    assert_eq!(make.result, JobResult::Success, "{make:#?}");
    assert_eq!(storage.calls(), ["put_files make"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("storage/files/make/out/artifact.txt")).unwrap(),
        "made-from-v1\n"
    );

    let needs: HashMap<String, ir::JobResult> = [(
        "make".to_string(),
        ir::JobResult {
            result: "success".into(),
            ..Default::default()
        },
    )]
    .into();
    let (first, events) = job("use", &needs, 2);
    assert_eq!(first.result, JobResult::Success, "{first:#?}");
    assert_eq!(
        storage.calls(),
        ["files make", "cache_get", "cache_put", "put_files use"]
    );
    let tagged: Vec<(Option<usize>, String)> = events
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            RunEvent::Log { step, line, .. } => Some((*step, line.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        tagged,
        [
            (Some(1), "got-made-from-v1".to_string()),
            (Some(2), "ran".to_string())
        ],
        "logs carry their step"
    );

    let (second, _) = job("use", &needs, 3);
    assert_eq!(second.steps[1].outcome, StepOutcome::Cached);
    assert_eq!(
        storage.calls(),
        ["files make", "cache_get", "put_files use"],
        "a hit doesn't store again"
    );
    assert!(f.dir.join("storage/files/use/gen/file").is_file());
    assert!(
        !f.dir.join("unused-state").exists(),
        "run_job doesn't use state_dir"
    );
}

#[test]
fn storage_failures_end_the_job_with_the_storage_code() {
    let f = Fixture::new("run-job-storage");
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p = hod_pipeline::compile(
        "p.yaml",
        r#"
version: 0
on: [push]
jobs:
  make:
    steps:
      - run: mkdir -p out && echo made > out/a
        files: [out/]
  use:
    needs: [make]
    steps:
      - run: echo use
"#,
        &mut checker,
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(Source::from_dir(&f.src()).unwrap(), f.dir.join("state"));
    opts.docker = Arc::new(hod_executor::Host::new());
    let ev = ir::Event {
        r#type: "push".into(),
        r#ref: "refs/heads/main".into(),
        ..Default::default()
    };
    let storage = Arc::new(Recorded {
        root: f.dir.join("storage"),
        calls: Mutex::new(Vec::new()),
        fail: Some(StorageError::unavailable("the server is down")),
    });
    let needs: HashMap<String, ir::JobResult> = [(
        "make".to_string(),
        ir::JobResult {
            result: "success".into(),
            ..Default::default()
        },
    )]
    .into();
    let job = |name: &str, results: &HashMap<String, ir::JobResult>| {
        let def = p.ir.jobs.iter().find(|j| j.name == name).unwrap();
        run_job(
            JobRequest {
                pipeline: &p,
                event: &ev,
                job: name,
                results,
                needs: &p.concrete_needs(def),
                attempt: 1,
                run_attempt: 1,
                run_id: "r1",
                run_dir: &f.dir.join(name),
                opts: &opts,
            },
            storage.clone(),
            Arc::new(Collect::default()),
        )
        .unwrap()
    };

    let make = job("make", &HashMap::new());
    assert_eq!(make.result, JobResult::Error, "{make:#?}");
    assert_eq!(make.code, Some(ReasonCode::Storage));
    assert_eq!(make.reason, "storing files: the server is down");
    assert_eq!(
        make.steps.len(),
        1,
        "the steps that ran are kept: {make:#?}"
    );
    assert_eq!(
        storage.calls(),
        ["put_files make"],
        "the engine doesn't retry"
    );

    let used = job("use", &needs);
    assert_eq!(used.code, Some(ReasonCode::Storage), "{used:#?}");
    assert_eq!(
        used.reason,
        "fetching the files of make: the server is down"
    );
    assert!(used.steps.is_empty(), "no step runs without its inputs");
}

#[test]
fn run_job_rejects_unknown_jobs_and_honours_cancel() {
    let f = Fixture::new("run-job-cancel");
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p = hod_pipeline::compile(
        "p.yaml",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: echo a\n",
        &mut checker,
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(Source::from_dir(&f.src()).unwrap(), f.dir.join("state"));
    opts.docker = Arc::new(hod_executor::Host::new());
    let ev = ir::Event::default();
    let storage = Arc::new(Recorded {
        root: f.dir.join("storage"),
        calls: Mutex::new(Vec::new()),
        fail: None,
    });
    let results = HashMap::new();
    let run_dir = f.dir.join("run");
    let req = |job| JobRequest {
        pipeline: &p,
        event: &ev,
        job,
        results: &results,
        needs: &[],
        attempt: 1,
        run_attempt: 1,
        run_id: "r",
        run_dir: &run_dir,
        opts: &opts,
    };
    let err = run_job(req("nope"), storage.clone(), Arc::new(Collect::default())).unwrap_err();
    assert!(err.to_string().contains("no job \"nope\""), "{err}");

    opts.cancel.store(true, Ordering::SeqCst);
    let report = run_job(req("a"), storage, Arc::new(Collect::default())).unwrap();
    assert_eq!(report.result, JobResult::Cancelled);
    assert!(report.steps.is_empty(), "a cancelled job starts nothing");
}

#[test]
fn on_the_host_only_workspace_paths_are_cached() {
    let f = Fixture::new("deps-host");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  deps:
    cache:
      - paths: [vendor, /tmp/hod-never-cached]
        key_files: [input.txt]
    steps:
      - run: cat vendor/f 2>/dev/null || echo empty; mkdir -p vendor && echo kept > vendor/f
"#;
    let (r, logs) = f.run(pipeline, |_| {});
    assert!(r.success(), "{r:#?}");
    let lines = logs.logs("deps");
    assert!(lines.contains(&"empty".to_string()), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.contains(
            "/tmp/hod-never-cached is outside the workspace; on this executor only workspace paths are cached"
        )),
        "{lines:?}"
    );
    let (_, logs) = f.run(pipeline, |_| {});
    assert!(
        logs.logs("deps").contains(&"kept".to_string()),
        "{:?}",
        logs.logs("deps")
    );
}

/// Changes `input.txt` when job `a` starts, after the run copied the source.
struct EditOnStart {
    file: PathBuf,
    events: Collect,
}

impl Reporter for EditOnStart {
    fn report(&self, e: RunEvent) {
        if matches!(&e, RunEvent::JobStarted { job, .. } if job == "a") {
            fs::write(&self.file, "v2").unwrap();
        }
        self.events.report(e);
    }
}

#[test]
fn jobs_start_from_the_source_as_it_was_when_the_run_started() {
    let f = Fixture::new("snapshot");
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p = hod_pipeline::compile(
        "p.yaml",
        "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: cat input.txt}]\n  b:\n    needs: [a]\n    steps: [{run: cat input.txt}]\n",
        &mut checker,
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let mut opts = Options::new(Source::from_dir(&f.src()).unwrap(), f.dir.join("state"));
    opts.docker = Arc::new(hod_executor::Host::new());
    let reporter = Arc::new(EditOnStart {
        file: f.src().join("input.txt"),
        events: Collect::default(),
    });
    let r = run(&p, &ir::Event::default(), &opts, reporter.clone()).unwrap();
    assert!(r.success(), "{r:#?}");
    assert_eq!(reporter.events.logs("a"), ["v1"]);
    assert_eq!(reporter.events.logs("b"), ["v1"]);
    assert!(!r.dir.join("source").exists(), "the copy is removed");
}

#[test]
fn matrix_instances_run_with_their_values() {
    let f = Fixture::new("matrix-values");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  t:
    matrix: {os: [linux, macos], v: ['1.20']}
    env: {OS: '${{ matrix.os }}'}
    steps:
      - run: echo "$HOD_JOB|$OS|$V"
        env: {V: '${{ matrix.v }}'}
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    assert_eq!(logs.logs("t (linux, 1.20)"), ["t (linux, 1.20)|linux|1.20"]);
    assert_eq!(logs.logs("t (macos, 1.20)"), ["t (macos, 1.20)|macos|1.20"]);
}

const MERGE: &str = r#"
version: 0
on: [push]
jobs:
  build:
    matrix: {t: [x, y]}
    env: {T: '${{ matrix.t }}'}
    steps:
      - run: mkdir -p dist/$T && echo $T > dist/$T/bin && echo same > dist/README
        files: [dist/]
  release:
    needs: [build]
    steps:
      - run: cat dist/x/bin dist/y/bin dist/README
        cache: {inputs: [input.txt]}
"#;

#[test]
fn needing_a_matrix_gets_every_instances_outputs() {
    let f = Fixture::new("matrix-merge");
    let (r, logs) = f.run(MERGE, |_| {});
    assert!(r.success(), "{r:#?}");
    assert_eq!(logs.logs("release"), ["x", "y", "same"]);
    let (again, _) = f.run(MERGE, |_| {});
    assert_eq!(
        again.job("release").unwrap().steps[0].outcome,
        StepOutcome::Cached,
        "the same outputs make the same cache key"
    );
}

#[test]
fn outputs_that_differ_at_one_path_fail_the_dependent() {
    let f = Fixture::new("matrix-conflict");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  build:
    matrix: {t: [x, y]}
    env: {T: '${{ matrix.t }}'}
    steps:
      - run: mkdir -p dist && echo $T > dist/bin
        files: [dist/]
  plain:
    steps:
      - run: echo p > shared
        files: [shared]
  other:
    steps:
      - run: mkdir shared && touch shared/f
        files: [shared/]
  release:
    needs: [build]
    steps: [{run: 'true'}]
  both:
    needs: [plain, other]
    steps: [{run: 'true'}]
"#,
        |_| {},
    );
    let release = r.job("release").unwrap();
    assert_eq!(release.result, JobResult::Failure);
    assert_eq!(release.code, Some(ReasonCode::OutputConflict));
    assert_eq!(
        release.reason,
        "build (x) and build (y) both have the file dist/bin, with different contents"
    );
    let both = r.job("both").unwrap();
    assert_eq!(both.code, Some(ReasonCode::OutputConflict));
    assert_eq!(
        both.reason,
        "plain has the file shared where other has a directory"
    );
}

#[test]
fn only_selects_a_matrix_or_one_instance() {
    let f = Fixture::new("matrix-only");
    let src = "version: 0\non: [push]\njobs:\n  t:\n    matrix: {x: [a, b]}\n    steps: [{run: 'true'}]\n  u:\n    needs: [t]\n    steps: [{run: 'true'}]\n";
    let names = |r: &RunReport| {
        let mut n: Vec<String> = r.jobs.iter().map(|j| j.name.clone()).collect();
        n.sort();
        n
    };
    let (r, _) = f.run(src, |o| o.only = Some(vec!["t".into()]));
    assert_eq!(names(&r), ["t (a)", "t (b)"]);
    let (r, _) = f.run(src, |o| o.only = Some(vec!["t (b)".into()]));
    assert_eq!(names(&r), ["t (b)"]);
    let (r, _) = f.run(src, |o| o.only = Some(vec!["u".into()]));
    assert_eq!(names(&r), ["t (a)", "t (b)", "u"]);
}

#[test]
fn max_parallel_limits_running_instances() {
    let f = Fixture::new("matrix-parallel");
    let log = f.dir.join("order.log");
    let src = format!(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {{x: [a, b, c]}}\n    max_parallel: 1\n    steps:\n      - run: echo start >> \"$LOG\"; sleep 0.2; echo end >> \"$LOG\"\n        env: {{LOG: '{}'}}\n",
        log.display()
    );
    let (r, _) = f.run(&src, |o| o.parallelism = 4);
    assert!(r.success(), "{r:#?}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "start\nend\nstart\nend\nstart\nend\n"
    );
}

#[test]
fn a_concurrency_group_runs_its_jobs_one_at_a_time() {
    let f = Fixture::new("concurrency-group");
    let log = f.dir.join("order.log");
    // a and b share a group; c is in its own, so it runs alongside.
    let src = format!(
        "version: 0\non: [push]\nconcurrency: {{group: whole-run, policy: cancel_other}}\njobs:\n  a:\n    concurrency: {{group: 'deploy-${{{{ event.branch }}}}'}}\n    steps: [{{run: 'echo start >> \"$LOG\"; sleep 0.2; echo end >> \"$LOG\"', env: {{LOG: '{log}'}}}}]\n  b:\n    concurrency: {{group: deploy-main, policy: cancel_other}}\n    steps: [{{run: 'echo start >> \"$LOG\"; sleep 0.2; echo end >> \"$LOG\"', env: {{LOG: '{log}'}}}}]\n  c:\n    concurrency: {{group: other}}\n    steps: [{{run: 'true'}}]\n",
        log = log.display()
    );
    let (r, _) = f.run(&src, |o| o.parallelism = 4);
    assert!(r.success(), "{r:#?}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "start\nend\nstart\nend\n"
    );
}

#[test]
fn a_group_that_fails_to_evaluate_fails_its_job() {
    let f = Fixture::new("concurrency-group-error");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    concurrency: {group: '${{ event.tag }}'}\n    steps: [{run: 'true'}]\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::Failure, "{a:#?}");
    assert_eq!(a.code, Some(ReasonCode::Expression));
    assert!(a.reason.contains("empty"), "{}", a.reason);
}

#[test]
fn fail_fast_cancels_the_other_instances() {
    let f = Fixture::new("matrix-fail-fast");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  queued:
    matrix: {x: [a, b, c]}
    fail_fast: true
    max_parallel: 1
    env: {X: '${{ matrix.x }}'}
    steps: [{run: 'test "$X" != a'}]
  running:
    matrix: {x: [a, b]}
    fail_fast: true
    env: {X: '${{ matrix.x }}'}
    steps:
      - run: 'if [ "$X" = a ]; then exit 1; fi; sleep 1'
      - run: 'true'
  plain:
    matrix: {x: [a, b]}
    env: {X: '${{ matrix.x }}'}
    steps: [{run: 'test "$X" != a'}]
"#,
        |o| o.parallelism = 8,
    );
    assert_eq!(result(&r, "queued (a)"), JobResult::Failure);
    for name in ["queued (b)", "queued (c)"] {
        let j = r.job(name).unwrap();
        assert_eq!(j.result, JobResult::Cancelled, "{name}");
        assert_eq!(j.reason, "fail_fast: queued (a) failed");
    }
    // The failed instance isn't cancelled by its own failure.
    let a = r.job("running (a)").unwrap();
    assert_eq!(a.result, JobResult::Failure, "{a:#?}");
    assert!(matches!(a.steps[1].outcome, StepOutcome::Skipped(_)));
    let b = r.job("running (b)").unwrap();
    assert_eq!(b.result, JobResult::Cancelled, "{b:#?}");
    assert_eq!(b.reason, "fail_fast: running (a) failed");
    assert_eq!(b.steps[1].outcome, StepOutcome::Cancelled);
    assert_eq!(result(&r, "plain (b)"), JobResult::Success, "no fail_fast");
}

#[test]
fn a_partly_skipped_matrix_doesnt_skip_its_dependents() {
    let f = Fixture::new("matrix-skip");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {x: [a, b]}\n    if: matrix.x == \"a\"\n    steps: [{run: 'true'}]\n  u:\n    needs: [t]\n    steps: [{run: 'true'}]\n  none:\n    matrix: {x: [a, b]}\n    if: 'false'\n    steps: [{run: 'true'}]\n  v:\n    needs: [none]\n    steps: [{run: 'true'}]\n",
        |_| {},
    );
    assert_eq!(result(&r, "t (b)"), JobResult::Skipped);
    assert_eq!(result(&r, "u"), JobResult::Success);
    assert_eq!(result(&r, "v"), JobResult::Skipped);
}

#[test]
fn a_step_that_runs_out_of_time_times_the_job_out() {
    let f = Fixture::new("step-timeout");
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: sleep 30\n        timeout: 1s\n      - run: 'true'\n  b:\n    needs: [a]\n    steps: [{run: 'true'}]\n",
        |o| o.stop_grace = Duration::from_millis(200),
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::TimedOut, "{a:#?}");
    assert_eq!(a.code, Some(ReasonCode::Timeout));
    assert_eq!(a.reason, "step 1 (sleep 30) ran out of time");
    assert_eq!(a.steps[0].outcome, StepOutcome::TimedOut);
    assert!(matches!(a.steps[1].outcome, StepOutcome::Skipped(_)));
    // timed_out reads as failure: b is skipped.
    assert_eq!(result(&r, "b"), JobResult::Skipped);
}

#[test]
fn a_job_that_runs_out_of_time_is_stopped() {
    let f = Fixture::new("job-timeout");
    let t = std::time::Instant::now();
    let (r, events) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    timeout: 1s\n    steps:\n      - run: sleep 30\n      - run: 'true'\n",
        |_| {},
    );
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::TimedOut, "{a:#?}");
    assert_eq!(a.code, Some(ReasonCode::Timeout));
    assert_eq!(a.reason, "the job ran out of time (1s)");
    assert!(
        events
            .logs("a")
            .contains(&"hod: the job ran out of time (1s): stopping it".to_string())
    );
}

#[test]
fn allowed_failures_let_the_job_and_the_run_go_on() {
    let f = Fixture::new("allow-failure");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  steps:
    steps:
      - run: exit 3
        allow_failure: {exit_codes: [3]}
      - run: 'true'
  job:
    allow_failure: true
    steps: [{run: exit 1}]
  after:
    needs: [job]
    if: jobs.job.result == "success"
    steps: [{run: 'true'}]
  other-code:
    allow_failure: {exit_codes: [3]}
    steps: [{run: exit 4}]
"#,
        |_| {},
    );
    let s = r.job("steps").unwrap();
    assert_eq!(s.result, JobResult::Success, "{s:#?}");
    assert!(s.steps[0].allowed);
    assert_eq!(s.steps[1].outcome, StepOutcome::Success);
    let j = r.job("job").unwrap();
    assert_eq!((j.result, j.allowed), (JobResult::Failure, true));
    // An allowed failure reads as success to the jobs that need it.
    assert_eq!(result(&r, "after"), JobResult::Success);
    let o = r.job("other-code").unwrap();
    assert_eq!((o.result, o.allowed), (JobResult::Failure, false));
    assert!(!r.success(), "other-code fails the run");
}

#[test]
fn hod_says_its_own_messages() {
    let f = Fixture::new("hod-says");
    let (_, events) = f.run(
        r#"
version: 0
on: [push]
jobs:
  steps:
    steps:
      - run: 'echo "hod: not really"; exit 3'
        allow_failure: {exit_codes: [3]}
"#,
        |_| {},
    );
    let said = events.said("steps");
    assert!(
        said.contains(&("hod: not really".to_string(), false)),
        "a program can't speak for Hod: {said:?}"
    );
    assert!(
        said.contains(&(
            "hod: the step failed, which allow_failure allows: going on".to_string(),
            true
        )),
        "{said:?}"
    );
}

#[test]
fn retries_run_a_job_again_until_a_rule_runs_out() {
    let f = Fixture::new("retry");
    let count = f.dir.join("count");
    let src = format!(
        r#"
version: 0
on: [push]
jobs:
  flaky:
    retry: [{{exit_codes: [7], max: 2}}]
    env: {{COUNT: '{count}'}}
    steps:
      - run: 'echo x >> "$COUNT"; test $(wc -l < "$COUNT") -ge 3 || exit 7'
  broken:
    retry: [{{exit_codes: [7], max: 2}}, {{when: timeout}}]
    steps: [{{run: exit 1}}]
"#,
        count = count.display()
    );
    let (r, events) = f.run(&src, |_| {});
    let flaky = r.job("flaky").unwrap();
    assert_eq!(flaky.result, JobResult::Success, "{flaky:#?}");
    assert_eq!(flaky.attempts, 3);
    assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 3);
    assert!(
        events
            .logs("flaky")
            .iter()
            .any(|l| l.contains("retry rule 1 runs it again (attempt 2)")),
        "{:?}",
        events.logs("flaky")
    );
    // Its logs are kept per attempt.
    let logs = r.dir.join("logs/flaky");
    assert!(logs.join("01.log").is_file() && logs.join("attempt-3/01.log").is_file());
    // No rule matches exit code 1.
    let broken = r.job("broken").unwrap();
    assert_eq!((broken.result, broken.attempts), (JobResult::Failure, 1));
}

#[test]
fn a_host_job_that_needs_a_container_is_a_config_failure() {
    let f = Fixture::new("host-config");
    let os = hod_executor::Host::os_label();
    let src = format!(
        r#"
version: 0
on: [push]
jobs:
  dind:
    runs-on: [{os}]
    docker: true
    retry: 2
    steps: [{{run: "true"}}]
"#
    );
    let (r, _) = f.run(&src, |_| {});
    let dind = r.job("dind").unwrap();
    // The same on every runner: a failure, not retried.
    assert_eq!(
        (dind.result, dind.code, dind.attempts),
        (JobResult::Failure, Some(ReasonCode::Config), 1),
        "{dind:#?}"
    );
    assert_eq!(dind.reason, "docker: true needs a container job");
}

#[test]
fn a_retried_instance_frees_its_max_parallel_slot() {
    let f = Fixture::new("retry-max-parallel");
    let mark = f.dir.join("failed-once");
    let src = format!(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {{x: [a, b]}}\n    max_parallel: 1\n    retry: 1\n    env: {{MARK: '{}'}}\n    steps: [{{run: 'if [ ! -f \"$MARK\" ]; then touch \"$MARK\"; exit 1; fi'}}]\n",
        mark.display()
    );
    let (r, _) = f.run(&src, |o| o.parallelism = 4);
    let failed_first = ["t (a)", "t (b)"]
        .into_iter()
        .map(|n| r.job(n).unwrap())
        .find(|j| j.attempts == 2)
        .expect("one instance was retried");
    assert_eq!(failed_first.result, JobResult::Success, "{failed_first:#?}");
    assert!(r.success(), "{r:#?}");
}

#[test]
fn fail_fast_waits_for_a_retry_to_fail() {
    let f = Fixture::new("retry-fail-fast");
    let mark = f.dir.join("failed-once");
    let src = format!(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {{x: [a, b]}}\n    fail_fast: true\n    retry: 1\n    env: {{X: '${{{{ matrix.x }}}}', MARK: '{}'}}\n    steps: [{{run: 'if [ \"$X\" = a ] && [ ! -f \"$MARK\" ]; then touch \"$MARK\"; exit 1; fi; sleep 1'}}]\n",
        mark.display()
    );
    let (r, _) = f.run(&src, |o| o.parallelism = 4);
    // a's first attempt failed and was retried, so it didn't cancel b.
    let a = r.job("t (a)").unwrap();
    assert_eq!((a.result, a.attempts), (JobResult::Success, 2), "{a:#?}");
    assert_eq!(result(&r, "t (b)"), JobResult::Success);
}

fn out_json(r: &RunReport, job: &str) -> Vec<(String, String)> {
    r.job(job)
        .unwrap()
        .outputs
        .iter()
        .map(|(k, v)| (k.clone(), hod_pipeline::outputs::to_json(v).to_string()))
        .collect()
}

#[test]
fn outputs_reach_the_if_and_env_of_jobs_that_need_them() {
    let f = Fixture::new("values");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: |
          echo 1.2.0 > "$HOD_OUTPUTS/version"
          echo true > "$HOD_OUTPUTS/publish"
        outputs: {version: string, publish: bool}
      - run: |
          printf '["a","b"]' > "$HOD_OUTPUTS/targets"
          echo " 3 " > "$HOD_OUTPUTS/n"
          echo "seen $(cat "$HOD_OUTPUTS/version")"
        outputs: {targets: list(string), n: int}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish && jobs.plan.outputs.n == 3
    env:
      V: ${{ jobs.plan.outputs.version }}
      T: ${{ jobs.plan.outputs.targets.join(",") }}
    steps:
      - run: test "$V" = 1.2.0 && test "$T" = a,b && echo "release $V"
  skipped:
    needs: [plan]
    if: '!jobs.plan.outputs.publish'
    steps: [{run: 'true'}]
"#,
        |_| {},
    );
    assert!(
        r.job("release").unwrap().result == JobResult::Success,
        "{r:#?}"
    );
    assert_eq!(result(&r, "skipped"), JobResult::Skipped);
    assert_eq!(
        out_json(&r, "plan"),
        [
            ("n".to_string(), "3".to_string()),
            ("publish".into(), "true".into()),
            ("targets".into(), r#"["a","b"]"#.into()),
            ("version".into(), r#""1.2.0""#.into()),
        ]
    );
    assert!(logs.logs("plan").contains(&"seen 1.2.0".to_string()));
    assert!(logs.logs("release").contains(&"release 1.2.0".to_string()));
}

#[test]
fn outputs_that_are_missing_or_malformed_fail_the_job() {
    let f = Fixture::new("bad-values");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  missing:
    steps:
      - run: 'true'
        outputs: {v: string}
      - run: echo never
  wrong:
    retry: 2
    allow_failure: true
    steps:
      - run: echo yes > "$HOD_OUTPUTS/ok"
        outputs: {ok: bool}
  big:
    steps:
      - run: head -c 17000 /dev/zero | tr '\0' x > "$HOD_OUTPUTS/blob"
        outputs: {blob: string}
  many:
    steps:
      - run: |
          for i in 1 2 3 4 5; do head -c 15000 /dev/zero | tr '\0' x > "$HOD_OUTPUTS/o$i"; done
        outputs: {o1: string, o2: string, o3: string, o4: string, o5: string}
"#,
        |_| {},
    );
    let job = |n: &str| {
        let j = r.job(n).unwrap();
        (j.result, j.code, j.reason.clone())
    };
    assert_eq!(
        job("missing"),
        (
            JobResult::Failure,
            Some(ReasonCode::MissingOutput),
            "step 1 (true) failed: the step declares the output \"v\", but didn't write $HOD_OUTPUTS/v".into()
        )
    );
    let missing = r.job("missing").unwrap();
    assert!(matches!(missing.steps[1].outcome, StepOutcome::Skipped(_)));
    assert!(missing.outputs.is_empty());
    assert_eq!(
        job("wrong"),
        (
            JobResult::Failure,
            Some(ReasonCode::BadOutput),
            "step 1 (echo yes > \"$HOD_OUTPUTS/ok\") failed: output \"ok\" (bool): a bool is true or false, not \"yes\"".into()
        )
    );
    // Neither the job's retry: nor its allow_failure: takes a bad output:
    // it would be written the same again.
    let wrong = r.job("wrong").unwrap();
    assert_eq!(wrong.attempts, 1);
    assert!(!wrong.allowed);
    let (_, code, reason) = job("big");
    assert_eq!(code, Some(ReasonCode::BadOutput));
    assert!(
        reason.ends_with("output \"blob\" is 16.7 KiB, over the limit of 16 KiB per output; write it to a file and list it in `files:` instead"),
        "{reason}"
    );
    let (_, code, reason) = job("many");
    assert_eq!(code, Some(ReasonCode::BadOutput));
    assert!(
        reason
            .contains("the job's outputs take 73.3 KiB together, over the limit of 64 KiB per job"),
        "{reason}"
    );
}

#[test]
fn a_cache_hit_restores_the_steps_outputs() {
    let f = Fixture::new("values-cache");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  gen:
    steps:
      - run: date +%s%N > "$HOD_OUTPUTS/stamp"
        cache: {inputs: [input.txt]}
        outputs: {stamp: string}
  use:
    needs: [gen]
    env: {S: '${{ jobs.gen.outputs.stamp }}'}
    steps: [{run: 'echo "got $S"'}]
"#;
    let (first, _) = f.run(pipeline, |_| {});
    let (second, logs) = f.run(pipeline, |_| {});
    let gen2 = second.job("gen").unwrap();
    assert_eq!(gen2.steps[0].outcome, StepOutcome::Cached);
    assert_eq!(out_json(&second, "gen"), out_json(&first, "gen"));
    let stamp = out_json(&first, "gen")[0].1.trim_matches('"').to_string();
    assert!(logs.logs("use").contains(&format!("got {stamp}")));
}

#[test]
fn matrix_instances_that_disagree_on_an_output_fail_who_reads_it() {
    let f = Fixture::new("values-matrix");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  build:
    matrix: {t: [x, y]}
    env: {T: '${{ matrix.t }}'}
    steps:
      - run: echo 1.0 > "$HOD_OUTPUTS/version" && echo $T > "$HOD_OUTPUTS/target"
        outputs: {version: string, target: string}
  same:
    needs: [build]
    env: {V: '${{ jobs.build.outputs.version }}'}
    steps: [{run: 'test "$V" = 1.0'}]
  differ:
    needs: [build]
    if: jobs.build.outputs.target != ""
    steps: [{run: 'true'}]
"#,
        |_| {},
    );
    assert_eq!(result(&r, "same"), JobResult::Success);
    let differ = r.job("differ").unwrap();
    assert_eq!(differ.code, Some(ReasonCode::OutputConflict));
    assert_eq!(
        differ.reason,
        "build (x) and build (y) wrote different values for output \"target\" (\"x\" and \"y\"), which differ reads"
    );
}

#[test]
fn reading_outputs_of_a_job_that_failed_is_an_error_unless_guarded() {
    let f = Fixture::new("values-failed");
    let (r, _) = f.run(
        r#"
version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: echo true > "$HOD_OUTPUTS/ok" && exit 1
        outputs: {ok: bool}
  guarded:
    needs: [plan]
    if: jobs.plan.result == "success" && jobs.plan.outputs.ok
    steps: [{run: 'true'}]
  unguarded:
    needs: [plan]
    if: jobs.plan.result != "cancelled" && jobs.plan.outputs.ok
    steps: [{run: 'true'}]
"#,
        |_| {},
    );
    assert_eq!(result(&r, "guarded"), JobResult::Skipped);
    let u = r.job("unguarded").unwrap();
    assert_eq!(u.code, Some(ReasonCode::Expression));
    assert!(
        u.reason
            .contains("jobs.plan.outputs.ok: plan ended with failure, so it has no outputs"),
        "{}",
        u.reason
    );
}

fn secret(opts: &mut Options, name: &str, value: &str) {
    opts.secrets
        .insert(name.into(), secrecy::SecretString::from(value.to_string()));
}

#[test]
fn a_granted_step_gets_its_secret_and_no_other_step_does() {
    let f = Fixture::new("secrets");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  deploy:
    steps:
      - run: test ! -e "$HOD_SECRETS/HOD_T_KEY" && test -z "${HOD_T_TOKEN:-}" && echo before
      - run: |
          test "$(stat -c %a "$HOD_SECRETS/HOD_T_KEY")" = 400
          echo "file $(cat "$HOD_SECRETS/HOD_T_KEY")"
          echo "env $HOD_T_TOKEN"
          printf '%s\n' "$HOD_T_MULTI" | sed 's/^/multi /'
        secrets:
          - { name: HOD_T_KEY, env: HOD_T_TOKEN }
          - HOD_T_MULTI
      - run: test ! -e "$HOD_SECRETS/HOD_T_KEY" && test -z "${HOD_T_TOKEN:-}" && echo after
"#;
    let (r, logs) = f.run(pipeline, |o| {
        secret(o, "HOD_T_KEY", "s3cret-value");
        secret(o, "HOD_T_MULTI", "line-one\nline-two\n");
    });
    assert!(r.success(), "{r:#?} {:?}", logs.logs("deploy"));
    assert_eq!(
        logs.logs("deploy"),
        ["before", "file ***", "env ***", "multi ", "after"],
        "values are masked; an unmapped secret has no variable"
    );
    let log = fs::read_to_string(r.dir.join("logs/deploy/02.log")).unwrap();
    assert!(log.contains("file ***") && !log.contains("s3cret"), "{log}");
    assert!(
        !r.dir.join("secrets/deploy").exists(),
        "the secrets directory goes with the job"
    );
}

#[test]
fn a_grant_with_as_puts_the_secret_under_that_name() {
    let f = Fixture::new("secrets-as");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  deploy:
    steps:
      - run: |
          test ! -e "$HOD_SECRETS/HOD_T_KEY"
          echo "file $(cat "$HOD_SECRETS/HOD_T_SEEN")"
          echo "env $HOD_T_TOKEN"
        secrets: [{ name: HOD_T_KEY, as: HOD_T_SEEN, env: HOD_T_TOKEN }]
"#;
    let (r, logs) = f.run(pipeline, |o| secret(o, "HOD_T_KEY", "s3cret-value"));
    assert!(r.success(), "{r:#?} {:?}", logs.logs("deploy"));
    assert_eq!(logs.logs("deploy"), ["file ***", "env ***"]);
}

/// Tokens that expire in 1.5 s, numbered, so refreshes show.
struct FakeIdentities(std::sync::atomic::AtomicU32);

impl hod_engine::Identities for FakeIdentities {
    fn token(
        &self,
        _job: &str,
        step: usize,
        grant: &ir::StepIdentity,
    ) -> Result<hod_engine::Token, String> {
        let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(hod_engine::Token {
            value: format!("jwt-{step}-{}-{}-{n:04}", grant.name, grant.audience).into(),
            expires_in: Some(Duration::from_millis(1500)),
        })
    }
}

#[test]
fn a_host_step_gets_fresh_masked_tokens_and_no_other_step_does() {
    let f = Fixture::new("identity");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  deploy:
    steps:
      - run: test -z "${HOD_IDENTITY_TOKEN_FILE:-}" && echo before
      - run: |
          test "$(stat -c %a "$HOD_IDENTITY_TOKEN_FILE")" = 400
          a=$(cat "$HOD_IDENTITY_TOKEN_FILE")
          echo "token $a"
          for i in $(seq 100); do
            if [ "$a" != "$(cat "$HOD_IDENTITY_TOKEN_FILE")" ]; then echo refreshed; break; fi
            sleep 0.1
          done
        identity: {audience: sts.amazonaws.com}
      - run: test -z "${HOD_IDENTITY_TOKEN_FILE:-}" && echo after
"#;
    let (r, logs) = f.run(pipeline, |o| {
        o.identities = Some(Arc::new(FakeIdentities(Default::default())));
    });
    assert!(r.success(), "{r:#?} {:?}", logs.logs("deploy"));
    assert_eq!(
        logs.logs("deploy"),
        ["before", "token ***", "refreshed", "after"]
    );
    let log = fs::read_to_string(r.dir.join("logs/deploy/02.log")).unwrap();
    assert!(!log.contains("jwt-"), "{log}");
    assert!(
        !r.dir.join("identity/deploy").exists(),
        "the token directory goes with the job"
    );
}

#[test]
fn a_step_granted_identity_fails_its_job_where_nothing_signs_tokens() {
    let f = Fixture::new("no-identity");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: echo ran
      - run: echo never
        identity: {audience: x}
"#;
    let (r, logs) = f.run(pipeline, |_| {});
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Secret), "{a:#?}");
    assert!(
        a.reason.contains("step 2 (echo never) is granted identity"),
        "{}",
        a.reason
    );
    assert!(logs.logs("a").is_empty(), "nothing ran");
}

#[test]
fn a_job_level_grant_reaches_every_step_and_masks_setup_and_output() {
    let f = Fixture::new("job-secrets");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    secrets: [HOD_T_KEY]
    steps:
      - run: cat "$HOD_SECRETS/HOD_T_KEY"; echo
      - run: echo "again $(cat "$HOD_SECRETS/HOD_T_KEY")" >&2
"#;
    let (r, logs) = f.run(pipeline, |o| secret(o, "HOD_T_KEY", "job-wide-value"));
    assert!(r.success(), "{r:#?}");
    assert_eq!(logs.logs("a"), ["***", "again ***"]);
}

#[test]
fn a_missing_secret_fails_the_job_before_it_starts() {
    let f = Fixture::new("missing-secret");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: echo ran
      - run: echo never
        secrets: [HOD_T_NOPE]
      - run: echo skipped
        if: false
        secrets: [HOD_T_ALSO_NOPE]
"#;
    let (r, logs) = f.run(pipeline, |_| {});
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Secret), "{a:#?}");
    assert!(
        a.reason.contains("secret HOD_T_NOPE isn't set; step 2"),
        "{}",
        a.reason
    );
    assert!(logs.logs("a").is_empty(), "nothing ran");
}

#[test]
fn an_output_that_contains_a_secret_fails_the_step() {
    let f = Fixture::new("secret-output");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: cat "$HOD_SECRETS/HOD_T_KEY" > "$HOD_OUTPUTS/leak"
        secrets: [HOD_T_KEY]
        outputs: { leak: string }
"#;
    let (r, _) = f.run(pipeline, |o| secret(o, "HOD_T_KEY", "outbound-value"));
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::BadOutput), "{a:#?}");
    assert!(
        a.reason.contains("output leak contains a secret"),
        "{}",
        a.reason
    );
}

#[test]
fn a_granted_step_is_warned_of_processes_earlier_steps_left() {
    let f = Fixture::new("leftovers");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - name: first
        run: echo first
        secrets: [HOD_T_KEY]
      - name: server
        run: sleep 30 >/dev/null 2>&1 &
      - name: plain
        run: echo plain
      - name: deploy
        run: echo deploy
        secrets: [HOD_T_KEY]
"#;
    let (r, logs) = f.run(pipeline, |o| secret(o, "HOD_T_KEY", "warned-value"));
    assert!(r.success(), "{r:#?}");
    let lines = logs.logs("a");
    let warnings: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("hod: warning"))
        .collect();
    assert_eq!(warnings.len(), 1, "only before deploy: {lines:#?}");
    assert!(
        warnings[0].contains("(HOD_T_KEY): step \"server\": sleep"),
        "{}",
        warnings[0]
    );
    let deploy = lines.iter().position(|l| l == "deploy").unwrap();
    assert!(lines[deploy - 1].starts_with("hod: warning"), "{lines:#?}");
}

#[test]
fn host_steps_dont_inherit_hidden_variables() {
    // Set by cargo and nextest for every test process.
    if std::env::var_os("CARGO_MANIFEST_DIR").is_none() {
        return;
    }
    let f = Fixture::new("hide-env");
    let pipeline = r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - run: test -z "${CARGO_MANIFEST_DIR:-}" && echo hidden
      - run: echo "granted $CARGO_MANIFEST_DIR"
        secrets: [{ name: HOD_T_KEY, env: CARGO_MANIFEST_DIR }]
"#;
    let (r, logs) = f.run(pipeline, |o| {
        secret(o, "HOD_T_KEY", "from-the-grant");
        o.hide_env = vec!["CARGO_MANIFEST_DIR".into()];
    });
    assert!(r.success(), "{r:#?} {:?}", logs.logs("a"));
    assert_eq!(logs.logs("a"), ["hidden", "granted ***"]);
}

#[test]
fn granted_secrets_leave_out_steps_and_jobs_that_cant_run() {
    let src = r#"
version: 0
on: [push]
jobs:
  build:
    steps:
      - run: x
        secrets: [ALWAYS]
      - run: x
        if: event.branch == "release"
        secrets: [RELEASE_ONLY]
  deploy:
    if: event.branch == "release"
    secrets: [DEPLOY_KEY]
    steps: [{run: x}]
  after:
    needs: [build]
    steps:
      - run: x
        if: jobs.build.result == "success"
        secrets: [MAYBE]
"#;
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let p = hod_pipeline::compile("p.yaml", src, &mut checker).unwrap_or_else(|d| panic!("{d}"));
    let on = |branch: &str| -> Vec<String> {
        let ev = ir::Event {
            r#type: "push".into(),
            branch: branch.into(),
            ..Default::default()
        };
        hod_engine::granted_secrets(&p, &ev, None)
            .unwrap()
            .into_iter()
            .collect()
    };
    assert_eq!(on("main"), ["ALWAYS", "MAYBE"]);
    assert_eq!(
        on("release"),
        ["ALWAYS", "DEPLOY_KEY", "MAYBE", "RELEASE_ONLY"]
    );
}

#[test]
fn steps_read_the_steps_before_them() {
    let f = Fixture::new("step-ids");
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - id: scan
        run: printf true >"$HOD_OUTPUTS/found"; printf 3 >"$HOD_OUTPUTS/n"
        outputs: {found: bool, n: int}
      - id: never
        run: "false"
        if: '!steps.scan.outputs.found'
      - run: echo "n=$N never=$NEVER"
        if: steps.scan.result == "success" && steps.scan.outputs.found
        env:
          N: ${{ steps.scan.outputs.n + 1 }}
          NEVER: ${{ steps.never.result }}
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    let a = r.job("a").unwrap();
    assert!(
        matches!(a.steps[1].outcome, StepOutcome::Skipped(_)),
        "{:?}",
        a.steps[1].outcome
    );
    assert_eq!(a.steps[2].outcome, StepOutcome::Success);
    assert!(
        logs.logs("a").iter().any(|l| l == "n=4 never=skipped"),
        "{:?}",
        logs.logs("a")
    );
}

/// A `runs: job` component: inputs three ways, outputs for later steps,
/// and exports (a variable and PATH) for every step after it.
const TOOL: &str = r#"name: tool
runs: job
entrypoint: bin/run
inputs:
  greeting: string
  names: {type: list(string), default: [a, b]}
  loud: {type: bool, default: "false"}
outputs: {said: string, count: int}
exports:
  path: true
  env: [TOOL_HOME]
requires: [sh]
"#;

const TOOL_RUN: &str = r#"#!/bin/sh
set -eu
echo "env=$HOD_INPUT_GREETING file=$(cat "$HOD_INPUTS/greeting") names=$HOD_INPUT_NAMES json=$(cat "$HOD_INPUTS.json")"
mkdir -p "$HOD_WORKSPACE/tool-bin"
printf '#!/bin/sh\necho hello from the tool\n' >"$HOD_WORKSPACE/tool-bin/the-tool"
chmod +x "$HOD_WORKSPACE/tool-bin/the-tool"
printf '%s' "$HOD_INPUT_GREETING" >"$HOD_OUTPUTS/said"
printf 2 >"$HOD_OUTPUTS/count"
printf '{"env":"TOOL_HOME","value":"/opt/tool"}\n{"path":"%s"}\n' "$HOD_WORKSPACE/tool-bin" >>"$HOD_EXPORTS"
"#;

#[test]
fn a_job_component_passes_inputs_outputs_and_exports() {
    let f = Fixture::new("component-job");
    f.file(".hod/components/tool/component.yaml", TOOL, false);
    f.file(".hod/components/tool/bin/run", TOOL_RUN, true);
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  a:
    steps:
      - id: tool
        uses: ./.hod/components/tool
        with: {greeting: hi}
      - run: echo "said=$SAID count=$COUNT home=$TOOL_HOME" && the-tool
        env:
          SAID: ${{ steps.tool.outputs.said }}
          COUNT: ${{ steps.tool.outputs.count + 1 }}
"#,
        |_| {},
    );
    assert!(r.success(), "{r:#?}\n{:?}", logs.logs("a"));
    let lines = logs.logs("a");
    assert!(
        lines.iter().any(|l| l
            == r#"env=hi file=hi names=["a","b"] json={"greeting":"hi","loud":false,"names":["a","b"]}"#),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l == "said=hi count=3 home=/opt/tool"),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l == "hello from the tool"),
        "{lines:?}"
    );
}

#[test]
fn an_undeclared_export_fails_the_step() {
    let f = Fixture::new("component-bad-export");
    f.file(
        ".hod/components/x/component.yaml",
        "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\nexports: {env: [OK]}\n",
        false,
    );
    f.file(
        ".hod/components/x/run.sh",
        "echo '{\"env\":\"OTHER\",\"value\":\"1\"}' >>\"$HOD_EXPORTS\"\n",
        false,
    );
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/x\n      - run: echo never\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::BadExport), "{a:#?}");
    assert!(
        a.reason
            .contains("exports OTHER, which its component.yaml doesn't declare"),
        "{}",
        a.reason
    );
}

#[test]
fn a_step_cant_change_a_component_a_later_step_runs() {
    let f = Fixture::new("component-snapshot");
    f.file(
        ".hod/components/x/component.yaml",
        "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\n",
        false,
    );
    f.file(".hod/components/x/run.sh", "echo original\n", false);
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: echo 'echo changed' >.hod/components/x/run.sh\n      - uses: ./.hod/components/x\n",
        |_| {},
    );
    assert!(r.success(), "{r:#?}");
    let lines = logs.logs("a");
    assert!(lines.iter().any(|l| l == "original"), "{lines:?}");
    assert!(!lines.iter().any(|l| l == "changed"), "{lines:?}");
}

#[test]
fn a_component_says_what_its_image_is_missing() {
    let f = Fixture::new("component-requires");
    f.file(
        ".hod/components/x/component.yaml",
        "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\nrequires: [no-such-tool-hod]\n",
        false,
    );
    f.file(".hod/components/x/run.sh", "echo ran\n", false);
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/x\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.steps[0].outcome, StepOutcome::Failure(127));
    let lines = logs.logs("a");
    assert!(
        lines.iter().any(|l| l
            == "hod: ./.hod/components/x needs no-such-tool-hod, which this job's image doesn't have"),
        "{lines:?}"
    );
}

#[test]
fn a_container_component_needs_a_container_job() {
    let f = Fixture::new("component-on-host");
    f.file(
        ".hod/components/c/component.yaml",
        "name: c\nimage: alpine:3.22\nentrypoint: /bin/true\n",
        false,
    );
    // The host executor stands in for Docker here, and it has no
    // containers to give (on macOS and Windows hosts, prepare() refuses
    // such a job before it starts).
    let (r, _) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/c\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert!(
        matches!(&a.steps[0].outcome, StepOutcome::Error(e) if e.contains("need a container job")),
        "{a:#?}"
    );
}

/// A `runs: job` component named `name` whose post prints the job's status
/// and fails if `fail_post`.
fn post_component(f: &Fixture, name: &str, fail_post: bool) {
    f.file(
        &format!(".hod/components/{name}/component.yaml"),
        &format!("name: {name}\nruns: job\nentrypoint: run.sh\nshell: sh\npost: {{entrypoint: post.sh, timeout: 30s}}\n"),
        false,
    );
    f.file(
        &format!(".hod/components/{name}/run.sh"),
        &format!("echo main {name}\n"),
        false,
    );
    let exit = if fail_post { "exit 4" } else { "true" };
    f.file(
        &format!(".hod/components/{name}/post.sh"),
        &format!("echo \"post {name} $HOD_JOB_STATUS\"; {exit}\n"),
        false,
    );
}

#[test]
fn posts_run_after_a_failure_in_reverse_order() {
    let f = Fixture::new("posts-failure");
    post_component(&f, "one", false);
    post_component(&f, "two", false);
    post_component(&f, "never", false);
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/one\n      - uses: ./.hod/components/two\n      - run: exit 3\n      - uses: ./.hod/components/never\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Script), "{a:#?}");
    let lines = logs.logs("a");
    let posts: Vec<&str> = lines
        .iter()
        .filter(|l| l.starts_with("post "))
        .map(String::as_str)
        .collect();
    assert_eq!(posts, ["post two failure", "post one failure"]);
    let names: Vec<&str> = a.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names[4..], ["post: never", "post: two", "post: one"]);
    assert!(matches!(a.steps[4].outcome, StepOutcome::Skipped(_)));
}

#[test]
fn a_failing_post_fails_a_job_that_succeeded() {
    let f = Fixture::new("posts-fail");
    post_component(&f, "one", true);
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/one\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.code, Some(ReasonCode::Post), "{a:#?}");
    assert!(a.reason.contains("post: one"), "{}", a.reason);
    assert!(logs.logs("a").iter().any(|l| l == "post one success"));
}

#[test]
fn posts_run_after_the_job_times_out() {
    let f = Fixture::new("posts-timeout");
    post_component(&f, "one", false);
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    timeout: 1s\n    steps:\n      - uses: ./.hod/components/one\n      - run: sleep 30\n",
        |_| {},
    );
    let a = r.job("a").unwrap();
    assert_eq!(a.result, JobResult::TimedOut, "{a:#?}");
    assert!(
        logs.logs("a").iter().any(|l| l == "post one cancelled"),
        "{:?}",
        logs.logs("a")
    );
}

/// A component that declares a cache is skipped on a hit, and its outputs
/// and exports come back as if it had run.
#[test]
fn a_cached_component_restores_its_outputs_and_exports() {
    let f = Fixture::new("component-cache");
    f.file(
        ".hod/components/gen/component.yaml",
        "name: gen\nruns: job\nentrypoint: run.sh\nshell: sh\ninputs: {n: string}\noutputs: {v: string}\nexports: {env: [GEN]}\ncache: {inputs: [input.txt]}\n",
        false,
    );
    f.file(
        ".hod/components/gen/run.sh",
        "echo generating\nprintf 'v%s' \"$HOD_INPUT_N\" >\"$HOD_OUTPUTS/v\"\necho '{\"env\":\"GEN\",\"value\":\"yes\"}' >>\"$HOD_EXPORTS\"\n",
        false,
    );
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: g\n        uses: ./.hod/components/gen\n        with: {n: \"1\"}\n      - run: echo \"got $V $GEN\"\n        env: {V: '${{ steps.g.outputs.v }}'}\n";
    for (run, want) in [(1, StepOutcome::Success), (2, StepOutcome::Cached)] {
        let (r, logs) = f.run(pipeline, |o| o.use_cache = true);
        let a = r.job("a").unwrap();
        assert_eq!(a.steps[0].outcome, want, "run {run}: {a:#?}");
        let lines = logs.logs("a");
        assert!(
            lines.iter().any(|l| l == "got v1 yes"),
            "run {run}: {lines:?}"
        );
        assert_eq!(
            lines.iter().any(|l| l == "generating"),
            run == 1,
            "run {run}: {lines:?}"
        );
    }
    // Another input misses.
    let (r, _) = f.run(&pipeline.replace("n: \"1\"", "n: \"2\""), |o| {
        o.use_cache = true
    });
    assert_eq!(r.job("a").unwrap().steps[0].outcome, StepOutcome::Success);
}

/// A `fresh: true` job runs every step, even a component that declares a
/// cache: it restores nothing, and stores nothing.
#[test]
fn a_fresh_job_never_uses_the_cache() {
    let f = Fixture::new("fresh-job");
    f.file(
        ".hod/components/gen/component.yaml",
        "name: gen\nruns: job\nentrypoint: run.sh\nshell: sh\ncache: {inputs: [input.txt]}\n",
        false,
    );
    f.file(".hod/components/gen/run.sh", "echo generating\n", false);
    let job = "    steps:\n      - uses: ./.hod/components/gen\n";
    let pipeline = format!("version: 0\non: [push]\njobs:\n  a:\n    fresh: true\n{job}");
    for run in 1..=2 {
        let (r, logs) = f.run(&pipeline, |o| o.use_cache = true);
        let a = r.job("a").unwrap();
        assert_eq!(
            a.steps[0].outcome,
            StepOutcome::Success,
            "run {run}: {a:#?}"
        );
        assert!(logs.logs("a").iter().any(|l| l == "generating"));
    }
    // Nor did it leave an entry for a job that isn't fresh.
    let (r, _) = f.run(
        &format!("version: 0\non: [push]\njobs:\n  a:\n{job}"),
        |o| o.use_cache = true,
    );
    assert_eq!(r.job("a").unwrap().steps[0].outcome, StepOutcome::Success);
}

/// A component's links: one to elsewhere in the repository is copied in,
/// one inside the component stays a link.
#[test]
fn links_in_a_component_resolve_in_the_repository() {
    let f = Fixture::new("component-links");
    f.file(
        "scripts/common.sh",
        "echo from common $(cat \"$HOD_COMPONENT_DIR/data/v\")\n",
        false,
    );
    f.file(".hod/components/x/real/v.txt", "v1\n", false);
    f.file(
        ".hod/components/x/component.yaml",
        "name: x\nruns: job\nentrypoint: run.sh\nshell: sh\n",
        false,
    );
    let link = |path: &str, target: &str| {
        std::os::unix::fs::symlink(target, f.src().join(path)).unwrap();
    };
    link(".hod/components/x/run.sh", "../../../scripts/common.sh");
    fs::create_dir_all(f.src().join(".hod/components/x/data")).unwrap();
    link(".hod/components/x/data/v", "../real/v.txt");
    let (r, logs) = f.run(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/x\n",
        |_| {},
    );
    assert!(r.success(), "{r:#?}\n{:?}", logs.logs("a"));
    assert!(
        logs.logs("a").iter().any(|l| l == "from common v1"),
        "{:?}",
        logs.logs("a")
    );
}

#[test]
fn a_template_runs_its_jobs_with_the_callers_steps_and_secrets() {
    let f = Fixture::new("template");
    f.file(
        ".hod/components/svc/component.yaml",
        r#"name: svc
inputs:
  greeting: {type: string, default: hello}
  loud: {type: bool, default: "false"}
  extra: {type: steps, default: []}
secrets: [token]
jobs:
  build:
    env: {GREETING: '${{ inputs.greeting }}', LOUD: '${{ inputs.loud }}'}
    steps:
      - id: say
        run: echo "build says $GREETING loud=$LOUD" && echo 1.2.3 >"$HOD_OUTPUTS/version"
        outputs: {version: string}
      - steps: ${{ inputs.extra }}
  publish:
    needs: [build]
    if: inputs.loud
    steps:
      - run: echo "publish has $(cat "$HOD_SECRETS/token") and $TOKEN"
        secrets: [{name: token, env: TOKEN}]
"#,
        false,
    );
    let (r, logs) = f.run(
        r#"
version: 0
on: [push]
jobs:
  svc:
    uses: ./.hod/components/svc
    with:
      greeting: '${{ "hi from " + event.branch }}'
      loud: true
      extra:
        - run: echo "extra sees $V"
          env: {V: '${{ steps.say.outputs.version }}'}
    secrets: {token: ORG_TOKEN}
  after:
    needs: [svc]
    env: {V: '${{ jobs["svc/build"].outputs.version }}'}
    steps: [{run: echo "after sees $V"}]
"#,
        |o| {
            o.secrets.insert(
                "ORG_TOKEN".into(),
                secrecy::SecretString::from("abc".to_string()),
            );
        },
    );
    assert!(r.success(), "{r:#?}");
    let build = logs.logs("svc/build");
    assert!(
        build
            .iter()
            .any(|l| l == "build says hi from main loud=true"),
        "{build:?}"
    );
    assert!(build.iter().any(|l| l == "extra sees 1.2.3"), "{build:?}");
    // The secret's value is masked in the log; the file and the env var
    // both have it, under the template's names.
    let publish = logs.logs("svc/publish");
    assert!(
        publish.iter().any(|l| l == "publish has *** and ***"),
        "{publish:?}"
    );
    let after = logs.logs("after");
    assert!(after.iter().any(|l| l == "after sees 1.2.3"), "{after:?}");
}

/// A step can put links in the workspace and `$HOD_OUTPUTS`, which are the
/// host's directories: the engine never follows one out of them
/// (bug sweep 2026-11-29, #1).
#[test]
fn links_never_lead_the_engine_out_of_the_job_directories() {
    let f = Fixture::new("link-escape");
    let outside = f.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), "host secret").unwrap();
    let pipeline = r#"
version: 0
on: [push]
jobs:
  output:
    steps:
      - run: ln -s OUTSIDE/secret "$HOD_OUTPUTS/v"
        outputs: {v: string}
  files:
    steps:
      - run: ln -s / x
        files: [x/OUTSIDE_REL/secret]
  inside:
    steps:
      - run: mkdir -p target/out && echo kept > target/out/a && ln -s target build
        files: [build/out]
  writer:
    steps:
      - run: rm evil && mkdir evil && echo key > evil/authorized_keys
        files: [evil]
  reader:
    needs: [writer]
    steps: [{run: 'true'}]
"#
    .replace(
        "OUTSIDE_REL",
        outside.strip_prefix("/").unwrap().to_str().unwrap(),
    )
    .replace("OUTSIDE", outside.to_str().unwrap());
    // Committed in the repository: the reader's workspace starts with it.
    std::os::unix::fs::symlink(&outside, f.src().join("evil")).unwrap();
    let (r, _) = f.run(&pipeline, |_| {});

    let output = r.job("output").unwrap();
    assert_eq!(output.code, Some(ReasonCode::BadOutput), "{output:#?}");
    assert!(
        output.reason.contains("outside the job's directory"),
        "{}",
        output.reason
    );
    assert!(output.outputs.is_empty());

    let files = r.job("files").unwrap();
    assert_eq!(files.result, JobResult::Failure, "{files:#?}");
    assert_eq!(files.code, Some(ReasonCode::BadOutput));
    assert!(
        files.reason.contains("outside the job's directory"),
        "{}",
        files.reason
    );

    assert_eq!(result(&r, "inside"), JobResult::Success);

    // The writer's files are a real directory; the reader's workspace has
    // the committed link where they go, so nothing lands outside.
    assert_eq!(result(&r, "writer"), JobResult::Success);
    let reader = r.job("reader").unwrap();
    assert_eq!(reader.result, JobResult::Failure, "{reader:#?}");
    assert_eq!(reader.code, Some(ReasonCode::OutputConflict));
    assert_eq!(
        reader.reason,
        "the files of writer: evil: a symlink leads outside the job's directory (only relative links that stay inside are followed)"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
}

/// A step cache entry whose files would land on a link out of the workspace
/// isn't restored: the step runs instead, and nothing is written outside.
#[test]
fn a_cache_entry_is_not_restored_through_a_link_out() {
    let f = Fixture::new("cache-link-escape");
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: test -L dist || { mkdir -p dist && echo built > dist/a; }\n        cache: {inputs: [input.txt]}\n        files: [dist/]\n";
    let (r, _) = f.run(pipeline, |o| o.use_cache = true);
    assert_eq!(r.job("a").unwrap().steps[0].outcome, StepOutcome::Success);
    // Committed since: the same key, but `dist` now leads out.
    let outside = f.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, f.src().join("dist")).unwrap();
    let (r, logs) = f.run(pipeline, |o| o.use_cache = true);
    let a = r.job("a").unwrap();
    assert!(r.success(), "{a:#?}");
    assert_eq!(
        a.steps[0].outcome,
        StepOutcome::Success,
        "{:?}",
        logs.logs("a")
    );
    assert!(
        logs.logs("a")
            .iter()
            .any(|l| l.contains("not restored") && l.contains("running the step")),
        "{:?}",
        logs.logs("a")
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}
