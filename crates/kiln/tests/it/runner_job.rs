//! `kiln runner job` driven by a fake supervisor over its pipe (ADR-0010):
//! the test sends the job, serves storage requests from a directory, and
//! checks the events. Skipped when Docker isn't available, unless
//! `KILN_REQUIRE_DOCKER` is set.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const SUCCESS: ir::JobOutcome = ir::JobOutcome::JOB_OUTCOME_SUCCESS;

use buffa::{Message, MessageField};
use kiln_executor::Docker;
use kiln_pipeline::ir;
use kiln_proto::kiln::internal::v1 as pipe;
use pipe::__buffa::oneof::{job_message, storage_reply, storage_request};

const PIPELINE: &str = r#"
version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - run: mkdir -p out && echo made > out/a.txt && echo first
        outputs: [out/]
      - run: echo second
  use:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt
      - run: mkdir -p gen && echo g > gen/f && echo ran
        cache:
          inputs: [input.txt]
        outputs: [gen/]
  slow:
    image: alpine:3.22
    steps:
      - run: echo started && sleep 60
  slow-dind:
    image: alpine:3.22
    docker: true
    steps:
      - run: docker run -d alpine:3.22 sleep 600 && echo started && sleep 60
"#;

fn write_frame(w: &mut impl Write, m: &impl Message) {
    let bytes = m.encode_to_vec();
    w.write_all(&(bytes.len() as u32).to_be_bytes()).unwrap();
    w.write_all(&bytes).unwrap();
    w.flush().unwrap();
}

fn read_frame(r: &mut impl Read) -> pipe::JobMessage {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)
        .expect("the job process ended without JobDone");
    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    r.read_exact(&mut buf).unwrap();
    pipe::JobMessage::decode_from_slice(&buf).unwrap()
}

/// A temp directory with a git repository (the checked-out source) and a
/// storage directory, shared by the jobs of one test.
struct Fixture {
    dir: PathBuf,
    pipeline: ir::Pipeline,
    /// Unique per test: container names derive from it, and tests run in
    /// parallel.
    run_id: String,
}

impl Fixture {
    fn new(name: &str) -> Option<Fixture> {
        if !Docker::available_for_tests() {
            return None;
        }
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-job-{name}"));
        let _ = fs::remove_dir_all(&dir);
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("input.txt"), "v1\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "input.txt"]] {
            let ok = Command::new("git")
                .args(args)
                .current_dir(&src)
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
        let pipeline = kiln_pipeline::compile("p.yaml", PIPELINE, &mut checker)
            .unwrap_or_else(|d| panic!("{d}"))
            .ir;
        Some(Fixture {
            dir,
            pipeline,
            run_id: format!("run-{name}"),
        })
    }

    fn storage(&self) -> PathBuf {
        self.dir.join("storage")
    }

    /// Starts `kiln runner job` for `job`, whose needs all succeeded, on a
    /// runner that allows `docker: true`.
    fn start(&self, job: &str, needs: &[&str], n: usize) -> Supervisor {
        self.start_with(job, needs, n, true, true)
    }

    /// Like [`Fixture::start`]; `cache` gives the job cache scopes, as the
    /// server does for every run but tags.
    fn start_with(
        &self,
        job: &str,
        needs: &[&str],
        n: usize,
        allow_docker: bool,
        cache: bool,
    ) -> Supervisor {
        let mut child = crate::kiln_cmd()
            .args(["runner", "job"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let assignment = ir::JobAssignment {
            job_id: format!("{job}-{n}"),
            run_id: self.run_id.clone(),
            job: MessageField::some(
                self.pipeline
                    .jobs
                    .iter()
                    .find(|j| j.name == job)
                    .cloned()
                    .unwrap(),
            ),
            vars: self.pipeline.vars.clone(),
            event: MessageField::some(ir::Event {
                r#type: "push".into(),
                r#ref: "refs/heads/main".into(),
                ..Default::default()
            }),
            job_results: needs
                .iter()
                .map(|n| {
                    (
                        n.to_string(),
                        ir::JobResult {
                            result: "success".into(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            needs: needs
                .iter()
                .map(|n| ir::NeededJob {
                    name: n.to_string(),
                    ..Default::default()
                })
                .collect(),
            cache: if cache {
                MessageField::some(ir::CacheAccess {
                    write_scope: "refs/heads/main".into(),
                    read_scopes: vec!["refs/heads/main".into()],
                    ..Default::default()
                })
            } else {
                MessageField::none()
            },
            ..Default::default()
        };
        let start = pipe::SupervisorMessage {
            message: Some(
                pipe::JobStart {
                    assignment: MessageField::some(assignment),
                    source_dir: self.dir.join("src").to_string_lossy().into_owned(),
                    work_dir: self
                        .dir
                        .join(format!("work-{job}-{n}"))
                        .to_string_lossy()
                        .into_owned(),
                    allow_docker,
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        };
        write_frame(&mut stdin, &start);
        Supervisor {
            child,
            stdin,
            stdout,
            storage: self.storage(),
            requests: Vec::new(),
            events: Vec::new(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The test's side of the pipe: answers storage requests from a directory.
struct Supervisor {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    storage: PathBuf,
    requests: Vec<String>,
    events: Vec<ir::JobEvent>,
}

impl Supervisor {
    /// Handles messages until `stop` returns true for an event, or the job
    /// ends. Returns `JobDone` if it ended.
    fn serve_until(
        &mut self,
        mut stop: impl FnMut(&ir::JobEvent) -> bool,
    ) -> Option<pipe::JobDone> {
        loop {
            match read_frame(&mut self.stdout).message {
                Some(job_message::Message::Event(e)) => {
                    let hit = stop(&e);
                    self.events.push(*e);
                    if hit {
                        return None;
                    }
                }
                Some(job_message::Message::Request(r)) => {
                    let result = self.handle(r.request.expect("request"));
                    let reply = pipe::SupervisorMessage {
                        message: Some(
                            pipe::StorageReply {
                                id: r.id,
                                result: Some(result),
                                ..Default::default()
                            }
                            .into(),
                        ),
                        ..Default::default()
                    };
                    write_frame(&mut self.stdin, &reply);
                }
                Some(job_message::Message::Done(d)) => {
                    assert!(self.child.wait().unwrap().success());
                    return Some(*d);
                }
                None => panic!("empty message"),
            }
        }
    }

    fn finish(&mut self) -> pipe::JobDone {
        self.serve_until(|_| false).unwrap()
    }

    fn handle(&mut self, r: storage_request::Request) -> storage_reply::Result {
        let found = |dir: PathBuf| {
            if dir.is_dir() {
                pipe::Found {
                    dir: dir.to_string_lossy().into_owned(),
                    exact: true,
                    ..Default::default()
                }
                .into()
            } else {
                pipe::NotFound::default().into()
            }
        };
        let store = |from: &str, to: PathBuf| {
            kiln_engine::copy_entry(Path::new(from), &to).unwrap();
            pipe::Stored::default().into()
        };
        match r {
            storage_request::Request::GetOutputs(g) => {
                self.requests.push(format!("get_outputs {}", g.job));
                found(self.storage.join("outputs").join(&g.job))
            }
            storage_request::Request::PutOutputs(p) => {
                self.requests.push(format!("put_outputs {}", p.job));
                store(&p.dir, self.storage.join("outputs").join(&p.job))
            }
            storage_request::Request::CacheGet(c) => {
                self.requests.push("cache_get".into());
                found(self.storage.join("cache").join(&c.key))
            }
            storage_request::Request::CachePut(c) => {
                self.requests.push("cache_put".into());
                store(&c.dir, self.storage.join("cache").join(&c.key))
            }
            storage_request::Request::DepsGet(d) => {
                self.requests.push("deps_get".into());
                let dir = self.storage.join("deps").join(&d.family);
                if dir.is_dir() {
                    pipe::Found {
                        dir: dir.to_string_lossy().into_owned(),
                        exact: false,
                        ..Default::default()
                    }
                    .into()
                } else {
                    pipe::NotFound::default().into()
                }
            }
            storage_request::Request::DepsPut(d) => {
                self.requests.push("deps_put".into());
                let to = self.storage.join("deps").join(&d.family);
                let _ = fs::remove_dir_all(&to);
                store(&d.dir, to)
            }
        }
    }

    /// Log lines per section of the job's log: `None` is the setup log,
    /// `Some(i)` step i. Checks that chunks cover the job's one log with no
    /// gaps.
    fn logs(&self) -> HashMap<Option<u32>, Vec<String>> {
        let mut logs: HashMap<Option<u32>, Vec<String>> = HashMap::new();
        let mut offset = 0;
        for e in &self.events {
            if let Some(ir::__buffa::oneof::job_event::Event::Log(c)) = &e.event {
                use ir::__buffa::oneof::log_chunk::Stream;
                let key = match &c.stream {
                    Some(Stream::Step(step)) => Some(*step),
                    Some(Stream::Setup(_)) => None,
                    other => panic!("a chunk of the job's log from {other:?}"),
                };
                assert_eq!(c.offset, offset, "chunks are contiguous in the job's log");
                offset += c.data.len() as u64;
                logs.entry(key)
                    .or_default()
                    .push(String::from_utf8_lossy(&c.data).trim_end().to_string());
            }
        }
        logs
    }

    fn outcomes(&self) -> Vec<(u32, ir::StepOutcome)> {
        self.events
            .iter()
            .filter_map(|e| match &e.event {
                Some(ir::__buffa::oneof::job_event::Event::StepFinished(f)) => match f.outcome {
                    buffa::EnumValue::Known(o) => Some((f.step, o)),
                    buffa::EnumValue::Unknown(n) => panic!("unknown outcome {n}"),
                },
                _ => None,
            })
            .collect()
    }
}

#[test]
fn runs_a_job_and_reports_its_events_and_outputs() {
    let Some(f) = Fixture::new("make") else {
        return;
    };
    let mut s = f.start("make", &[], 1);
    let done = s.finish();
    assert_eq!(done.outcome, SUCCESS, "{}", done.reason);

    let seqs: Vec<u64> = s.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    assert_eq!(done.last_seq, seqs.len() as u64);

    let logs = s.logs();
    assert!(
        logs[&None]
            .iter()
            .any(|l| l.starts_with("kiln: running on docker (alpine")),
        "{:?}",
        logs[&None]
    );
    assert_eq!(logs[&Some(0)], ["first"]);
    assert_eq!(logs[&Some(1)], ["second"]);
    use ir::StepOutcome as O;
    assert_eq!(
        s.outcomes(),
        [(0, O::STEP_OUTCOME_SUCCESS), (1, O::STEP_OUTCOME_SUCCESS)]
    );
    assert_eq!(s.requests, ["put_outputs make"]);
    assert_eq!(
        fs::read_to_string(f.storage().join("outputs/make/out/a.txt")).unwrap(),
        "made\n"
    );
}

#[test]
fn gets_needed_outputs_and_uses_the_step_cache() {
    let Some(f) = Fixture::new("use") else { return };
    let made = f.start("make", &[], 1).finish();
    assert_eq!(made.outcome, SUCCESS, "{}", made.reason);

    let mut first = f.start("use", &["make"], 2);
    let done = first.finish();
    assert_eq!(done.outcome, SUCCESS, "{}", done.reason);
    assert_eq!(first.logs()[&Some(0)], ["made"], "outputs of make arrived");
    assert_eq!(
        first.requests,
        [
            "get_outputs make",
            "cache_get",
            "cache_put",
            "put_outputs use"
        ]
    );

    let mut second = f.start("use", &["make"], 3);
    assert_eq!(second.finish().outcome, SUCCESS);
    use ir::StepOutcome as O;
    assert_eq!(
        second.outcomes(),
        [(0, O::STEP_OUTCOME_SUCCESS), (1, O::STEP_OUTCOME_CACHED)]
    );
    assert_eq!(
        second.requests,
        ["get_outputs make", "cache_get", "put_outputs use"]
    );
}

#[test]
fn a_job_without_cache_scopes_never_asks_for_the_cache() {
    let Some(f) = Fixture::new("nocache") else {
        return;
    };
    assert_eq!(f.start("make", &[], 1).finish().outcome, SUCCESS);
    for n in [2, 3] {
        let mut s = f.start_with("use", &["make"], n, true, false);
        assert_eq!(s.finish().outcome, SUCCESS);
        use ir::StepOutcome as O;
        assert_eq!(
            s.outcomes(),
            [(0, O::STEP_OUTCOME_SUCCESS), (1, O::STEP_OUTCOME_SUCCESS)]
        );
        assert_eq!(s.requests, ["get_outputs make", "put_outputs use"]);
    }
}

#[test]
fn sigterm_cancels_the_job_and_removes_its_containers() {
    cancel_removes_everything("cancel", "slow");
}

#[test]
fn sigterm_cancels_a_docker_job_and_removes_its_daemon() {
    // The sidecar, the containers it started, the job's /tmp volume and its
    // network all go.
    cancel_removes_everything("cancel-dind", "slow-dind");
}

#[test]
fn docker_jobs_fail_on_runners_that_dont_allow_them() {
    let Some(f) = Fixture::new("dind-refused") else {
        return;
    };
    let done = f.start_with("slow-dind", &[], 1, false, true).finish();
    // The job process reports the code; the server derives `error` from it.
    assert_eq!(
        done.outcome,
        ir::JobOutcome::JOB_OUTCOME_SETUP,
        "{}",
        done.reason
    );
    assert!(done.reason.contains("--allow-docker"), "{}", done.reason);
}

fn cancel_removes_everything(name: &str, job: &str) {
    let Some(f) = Fixture::new(name) else {
        return;
    };
    let mut s = f.start(job, &[], 1);
    let started = s.serve_until(|e| {
        matches!(&e.event, Some(ir::__buffa::oneof::job_event::Event::Log(c))
            if String::from_utf8_lossy(&c.data).contains("started"))
    });
    assert!(
        started.is_none(),
        "the job ended before it started sleeping"
    );
    let pid = s.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );

    let done = s.finish();
    assert_eq!(
        done.outcome,
        ir::JobOutcome::JOB_OUTCOME_CANCELLED,
        "{}",
        done.reason
    );
    use ir::StepOutcome as O;
    assert_eq!(s.outcomes(), [(0, O::STEP_OUTCOME_CANCELLED)]);
    let own = format!("label=dev.kiln.pid={pid}");
    for kind in ["container", "volume", "network"] {
        let left = Command::new("docker")
            .args([kind, "ls", "--quiet", "--filter", &own])
            .args(if kind == "container" {
                &["--all"][..]
            } else {
                &[][..]
            })
            .output()
            .unwrap();
        assert!(
            left.stdout.is_empty(),
            "{kind}s left behind: {}",
            String::from_utf8_lossy(&left.stdout)
        );
    }
}
