//! Executors: where a job's steps run (ARCHITECTURE.md, kiln runner).
//!
//! An [`Executor`] prepares an environment for one job ([`JobEnv`]) over a
//! workspace directory on the local disk, then runs each step in it. The
//! engine owns workspaces, caching and outputs; executors only run commands.
//!
//! - [`Docker`]: one long-lived container per job, one `docker exec` per
//!   step, with the workspace bind-mounted at [`WORKSPACE`]. Uses the `docker`
//!   CLI, so Docker contexts, rootless Docker and `DOCKER_HOST` work as they do
//!   for the user.
//! - [`Host`]: runs steps directly on this machine, in the workspace
//!   directory. For jobs that target the local OS without an image.

use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod docker;
mod host;

pub use docker::{DIND_IMAGE, DOCKER_HOST, Docker};
pub use host::Host;

/// Where the workspace is mounted inside containers.
pub const WORKSPACE: &str = "/workspace";

/// What a job needs from an executor.
#[derive(Debug, Clone)]
pub struct JobSpec {
    /// Unique name for the job's environment, such as `kiln-<run>-<job>`.
    pub name: String,
    /// Container image; ignored by [`Host`].
    pub image: String,
    /// The job's workspace on the local disk.
    pub workspace: PathBuf,
    /// A git directory to expose read-only at `<workspace>/.git`, if any.
    pub git_dir: Option<PathBuf>,
    /// Give the job its own Docker daemon and the `docker` CLI
    /// (`docker: true`). Only [`Docker`] supports it.
    pub docker: bool,
}

/// One step to run. Its `Debug` shows `secret_env`'s names, never values.
#[derive(Clone)]
pub struct StepSpec {
    /// The shell script. Runs with `bash -eo pipefail` if the environment has
    /// bash, else `sh -e`.
    pub script: String,
    /// Working directory relative to the workspace; empty for the workspace.
    pub dir: String,
    /// Environment variables, in addition to the environment's own.
    pub env: Vec<(String, String)>,
    /// Variables whose values must stay off command lines, such as a push
    /// grant's token (ADR-0014): executors pass them out of band, where
    /// `ps` can't show them. They come after `env`.
    pub secret_env: Vec<(String, String)>,
}

impl std::fmt::Debug for StepSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret_names: Vec<&str> = self.secret_env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("StepSpec")
            .field("script", &self.script)
            .field("dir", &self.dir)
            .field("env", &self.env)
            .field("secret_env", &secret_names)
            .finish()
    }
}

/// An executor error: the environment couldn't be prepared or a step couldn't
/// be started. A step that runs and fails is not an error; see [`JobEnv::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Prepares job environments.
pub trait Executor: Send + Sync {
    /// Short description for logs, such as `docker` or `host`.
    fn name(&self) -> &str;

    /// Prepares an environment for one job. `log` receives progress lines,
    /// such as image pulls.
    fn start(&self, job: &JobSpec, log: &mut dyn FnMut(&str)) -> Result<Box<dyn JobEnv>, Error>;

    /// Stops the running job started as `name` ([`JobSpec::name`]), so its
    /// step ends: the engine's `fail_fast`. The job's own [`JobEnv::finish`]
    /// still runs. The default does nothing: such jobs stop at their next
    /// step.
    fn interrupt(&self, name: &str) {
        let _ = name;
    }
}

/// A prepared environment for one job.
pub trait JobEnv: Send {
    /// What the steps run on, for step cache keys: the image ID for
    /// containers, the OS and architecture for the host.
    fn identity(&self) -> &str;

    /// Runs one step, sending each output line (stdout and stderr merged) to
    /// `log`. Returns the exit code; a signal is reported as 128 + its number,
    /// or -1 when unknown.
    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<i32, Error>;

    /// Tears the environment down. Called once, also after failures.
    fn finish(&mut self);

    /// Whether [`JobEnv::copy_in`] and [`JobEnv::copy_out`] work: paths
    /// outside the workspace can then be restored and saved (dependency
    /// caches). Not on the host, which keeps its own caches.
    fn can_copy(&self) -> bool {
        false
    }

    /// Copies `from` (a directory or file here) to `to`, an absolute path in
    /// the environment, owned by the user steps run as. What is already at
    /// `to` is merged with, not removed.
    fn copy_in(&mut self, from: &Path, to: &str) -> Result<(), Error> {
        let _ = (from, to);
        Err(Error("this executor can't copy files in".into()))
    }

    /// Copies `from`, an absolute path in the environment, to `to` here,
    /// which must not exist yet. Returns `false` if `from` doesn't exist.
    fn copy_out(&mut self, from: &str, to: &Path) -> Result<bool, Error> {
        let _ = (from, to);
        Err(Error("this executor can't copy files out".into()))
    }
}

/// The shell wrapper: `$1` is the script. stderr is merged into stdout so
/// lines keep their order.
const WRAPPER: &str = "exec 2>&1; if command -v bash >/dev/null 2>&1; then exec bash -eo pipefail -c \"$1\"; else exec sh -e -c \"$1\"; fi";

/// How long to keep reading a step's output after its process has exited.
/// A process it left in the background (`server &`) can hold the pipes open
/// for as long as it runs; the step doesn't wait for it.
const DRAIN: Duration = Duration::from_secs(1);

/// What the threads reading a step's process report.
enum Out {
    Line(String),
    Exited(std::io::Result<std::process::ExitStatus>),
}

/// Runs `cmd` with stdout and stderr streamed line by line to `log`, and
/// returns its exit code once it has exited and its output is read (or
/// [`DRAIN`] has passed since it exited).
pub(crate) fn stream(mut cmd: Command, log: &mut dyn FnMut(&str)) -> Result<i32, Error> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child: Child = cmd
        .spawn()
        .map_err(|e| Error(format!("running {program}: {e}")))?;
    let (tx, rx) = mpsc::channel::<Out>();
    let readers = [
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    ];
    for r in readers.into_iter().flatten() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(r);
            let mut buf = Vec::new();
            while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end_matches(['\n', '\r']).to_string();
                if tx.send(Out::Line(line)).is_err() {
                    return;
                }
                buf.clear();
            }
        });
    }
    thread::spawn(move || {
        let _ = tx.send(Out::Exited(child.wait()));
    });
    // Lines until the process exits and both pipes close; once it has
    // exited, only for a little longer.
    let mut status = None;
    let mut drain_until: Option<Instant> = None;
    loop {
        let msg = match drain_until {
            None => rx.recv().ok(),
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                rx.recv_timeout(left).ok()
            }
        };
        match msg {
            Some(Out::Line(line)) => log(&line),
            Some(Out::Exited(s)) => {
                status = Some(s);
                drain_until = Some(Instant::now() + DRAIN);
            }
            None => break,
        }
    }
    let status = status
        .ok_or_else(|| Error(format!("waiting for {program}: no exit status")))?
        .map_err(|e| Error(format!("waiting for {program}: {e}")))?;
    Ok(exit_code(status))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    -1
}

/// Joins a step's `dir` onto a base directory, rejecting paths that leave it.
pub(crate) fn join_dir(base: &Path, dir: &str) -> Result<PathBuf, Error> {
    let rel = Path::new(dir);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error(format!(
            "dir {dir:?} must be a path inside the workspace"
        )));
    }
    Ok(base.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_debug_shows_secret_names_not_values() {
        let step = StepSpec {
            script: "git push".into(),
            dir: String::new(),
            env: vec![("CI".into(), "true".into())],
            secret_env: vec![("GIT_CONFIG_VALUE_0".into(), "Bearer kjob_secret".into())],
        };
        let debug = format!("{step:?}");
        assert!(debug.contains("GIT_CONFIG_VALUE_0"), "{debug}");
        assert!(!debug.contains("kjob_secret"), "{debug}");
    }

    #[test]
    fn stream_merges_output_and_reports_exit_code() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out; echo err >&2; printf 'no newline'; exit 3"]);
        let mut lines = Vec::new();
        let code = stream(cmd, &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(code, 3);
        lines.sort();
        assert_eq!(lines, ["err", "no newline", "out"]);
    }

    #[test]
    fn a_step_does_not_wait_for_what_it_left_running() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo started"]);
        let mut lines = Vec::new();
        let t = Instant::now();
        let code = stream(cmd, &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(code, 0);
        assert_eq!(lines, ["started"]);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn join_dir_stays_inside() {
        assert_eq!(
            join_dir(Path::new("/w"), "web").unwrap(),
            Path::new("/w/web")
        );
        assert_eq!(join_dir(Path::new("/w"), "").unwrap(), Path::new("/w"));
        assert!(join_dir(Path::new("/w"), "../x").is_err());
        assert!(join_dir(Path::new("/w"), "/etc").is_err());
    }
}
