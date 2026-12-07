//! Executors: where a job's steps run (ARCHITECTURE.md, hod runner).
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
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

mod docker;
mod host;
mod mask;
pub mod signals;

pub use docker::{DIND_IMAGE, DOCKER_HOST, Docker, set_cleanup_scope};
pub use host::Host;
pub use mask::{MASK, MIN_VALUE, MaskStream, Masker, unmaskable};

/// Where the workspace is mounted inside containers.
pub const WORKSPACE: &str = "/workspace";

/// Whether a process with this ID exists (on this host). Elsewhere than
/// Unix, every process counts as alive, so nothing is swept.
pub fn process_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        use rustix::{io::Errno, process::Pid};
        // To kill(2), a negative ID is a group and 0 this process's own.
        let Some(pid) = Some(pid).filter(|&p| p > 0).and_then(Pid::from_raw) else {
            return false;
        };
        // A process this one may not signal exists all the same.
        matches!(
            rustix::process::test_kill_process(pid),
            Ok(()) | Err(Errno::PERM)
        )
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Where the job's outputs directory ([`JobSpec::outputs`]) is mounted
/// inside containers: `$HOD_OUTPUTS`.
pub const OUTPUTS: &str = "/hod/outputs";

/// Where a step's secrets are, one file each, inside containers:
/// `$HOD_SECRETS`, a tmpfs ([`JobSpec::secrets`]).
pub const SECRETS: &str = "/run/hod/secrets";

/// Where a step's OIDC tokens are, one file per grant, inside containers:
/// a tmpfs ([`JobSpec::identity`]).
pub const IDENTITY: &str = "/run/hod/identity";

/// Where the job's components ([`JobSpec::components`]) are mounted,
/// read-only, inside containers: one directory per step.
pub const COMPONENTS: &str = "/hod/components";

/// Where the job's step directories ([`JobSpec::steps_dir`]) are mounted
/// inside containers: a component step's inputs, outputs and exports.
pub const STEPS: &str = "/hod/steps";

/// The PATH when a container's image sets none: Docker's default.
pub const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Puts a component's exported file (design/components.md, section 4)
/// at `$1` for one step, as the step's user: `~/` is that user's home. A
/// file already there is moved aside to `<path>.hod-saved`. The contents
/// come on stdin; the file is mode 0600, writable, since tools such as
/// `docker` update their config. It fails if `<path>.hod-saved` is there
/// already: another step (a parallel job on the host) has the path, and
/// moving its file aside would lose the one it saved.
pub const PLACE_FILE: &str = r#"umask 077; case "$1" in "~/"*) f="$HOME/${1#"~/"}";; *) f="$1";; esac; { { [ ! -e "$f.hod-saved" ] && [ ! -L "$f.hod-saved" ]; } || { echo "$f.hod-saved is there: another step has $f placed, or was stopped before it put it back" >&2; exit 1; }; } && mkdir -p "$(dirname "$f")" && { { [ ! -e "$f" ] && [ ! -L "$f" ]; } || mv -f "$f" "$f.hod-saved"; } && cat >"$f" && chmod 600 "$f""#;

/// Removes what [`PLACE_FILE`] put at `$1`, and puts back what was there.
pub const UNPLACE_FILE: &str = r#"case "$1" in "~/"*) f="$HOME/${1#"~/"}";; *) f="$1";; esac; rm -f "$f"; { [ ! -e "$f.hod-saved" ] && [ ! -L "$f.hod-saved" ]; } || mv -f "$f.hod-saved" "$f""#;

/// What a job needs from an executor.
#[derive(Debug, Clone, Default)]
pub struct JobSpec {
    /// Unique name for the job's environment, such as `hod-<run>-<job>`.
    pub name: String,
    /// Container image; ignored by [`Host`].
    pub image: String,
    /// The job's workspace on the local disk.
    pub workspace: PathBuf,
    /// A git directory to expose read-only at `<workspace>/.git`, if any.
    pub git_dir: Option<PathBuf>,
    /// The directory steps write their outputs to (`$HOD_OUTPUTS`), if
    /// any: mounted at [`OUTPUTS`] in containers, used as it is on the host.
    pub outputs: Option<PathBuf>,
    /// Set when a step of the job has secrets: the directory they are
    /// written to on the host (`$HOD_SECRETS`), which the caller creates
    /// with mode 0700. Containers get a tmpfs at [`SECRETS`] instead.
    pub secrets: Option<PathBuf>,
    /// Set when a step of the job is granted OIDC identity: the directory
    /// its tokens are written to on the host, which the caller creates with
    /// mode 0700. Containers get a tmpfs at [`IDENTITY`] instead.
    pub identity: Option<PathBuf>,
    /// Variables of this process that steps must not inherit, such as where
    /// a secret's value was read from. Only [`Host`] inherits any.
    pub hide_env: Vec<String>,
    /// Give the job its own Docker daemon and the `docker` CLI
    /// (`docker: true`). Only [`Docker`] supports it.
    pub docker: bool,
    /// Containers that run beside the job (`services:`). They share its
    /// network namespace. Only [`Docker`] supports them.
    pub services: Vec<ServiceSpec>,
    /// Receives the services' output, line by line, while the job runs.
    pub service_log: ServiceLog,
    /// Masks the job's secrets in its steps' and services' output, before
    /// it is split into lines.
    pub masker: Masker,
    /// The components its steps run, copied when the job started: each
    /// directory here, and its name under [`COMPONENTS`], where containers
    /// get it read-only. The host uses the directories as they are.
    pub components: Vec<(PathBuf, String)>,
    /// The directory of its component steps' inputs, outputs and exports,
    /// if it has any: mounted at [`STEPS`] in containers.
    pub steps_dir: Option<PathBuf>,
    /// The images its `runs: container` components run in, pulled before
    /// the first step so a missing one fails the job's setup.
    pub images: Vec<String>,
    /// Its gateway guard (`guards:`), if it has one. Only [`Docker`]
    /// supports it.
    pub guard: Option<GuardSpec>,
}

/// A job's gateway guard (design/components.md, section 10): a
/// container on the job's internal network and on the outgoing one, the
/// job's only way out and its DNS. Started before the namespace owner,
/// it's ready once it writes `ready` in [`GuardSpec::dir`].
#[derive(Debug, Clone, Default)]
pub struct GuardSpec {
    /// Its component's origin, for messages.
    pub origin: String,
    /// Its image, pinned by digest when it's published.
    pub image: String,
    /// What runs in its image: an absolute path in it.
    pub entrypoint: String,
    /// Its variables: its inputs, and where its files are.
    pub env: Vec<(String, String)>,
    /// A directory of this machine's, mounted at [`GUARD`]: its inputs and
    /// the hosts the job's components name, written before it starts;
    /// `ready` and `report.jsonl`, which it writes.
    pub dir: PathBuf,
}

/// Where a guard's directory is ([`GuardSpec::dir`]).
pub const GUARD: &str = "/hod/guard";

/// One service of a job, with its templates rendered.
#[derive(Clone, Default)]
pub struct ServiceSpec {
    /// Its name: a DNS label, also its hostname in the job.
    pub name: String,
    /// Its image.
    pub image: String,
    /// Its environment. Values stay off command lines, like
    /// [`StepSpec::secret_env`].
    pub env: Vec<(String, String)>,
    /// Replaces the image's CMD when not empty.
    pub command: Vec<String>,
    /// Replaces the image's ENTRYPOINT when not empty. As in Docker, this
    /// also drops the image's CMD.
    pub entrypoint: Vec<String>,
    /// Ports that must be listening, when there's no `ready` and the image
    /// has no HEALTHCHECK. Empty: the image's EXPOSE.
    pub ports: Vec<u16>,
    /// A script run in the service with `sh -c` until it exits 0.
    pub ready: Option<String>,
    /// How long it may take to be ready.
    pub ready_timeout: Duration,
}

impl std::fmt::Debug for ServiceSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_names: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("ServiceSpec")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("env", &env_names)
            .field("command", &self.command)
            .field("entrypoint", &self.entrypoint)
            .field("ports", &self.ports)
            .field("ready", &self.ready)
            .field("ready_timeout", &self.ready_timeout)
            .finish()
    }
}

/// Where services' output goes: called with the service's name and one
/// line, from the threads that follow their logs.
#[derive(Clone)]
pub struct ServiceLog(pub Arc<ServiceLogFn>);

/// What [`ServiceLog`] calls: the service's name and one line.
pub type ServiceLogFn = dyn Fn(&str, &str) + Send + Sync;

impl ServiceLog {
    /// Sends one line of `service`'s output.
    pub fn line(&self, service: &str, line: &str) {
        (self.0)(service, line)
    }
}

impl Default for ServiceLog {
    fn default() -> Self {
        ServiceLog(Arc::new(|_, _| {}))
    }
}

impl fmt::Debug for ServiceLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceLog")
    }
}

/// A service that stopped while its job ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceExit {
    /// The service's name.
    pub name: String,
    /// Its exit code.
    pub code: i32,
}

/// Processes of a job the kernel's OOM killer killed, in one of its
/// containers ([`JobEnv::oom_kills`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OomKill {
    /// Where they ran.
    pub place: OomPlace,
    /// How many were killed: at least this many if `at_least`.
    pub processes: u64,
    /// Docker only said that something was killed (a container without a
    /// shell to read its counters with): `processes` is 1.
    pub at_least: bool,
    /// The container (or one its Docker daemon started) reached a memory
    /// limit; otherwise the machine, or a cgroup above the container, ran
    /// out of memory.
    pub limit: bool,
}

/// A container of a job, for [`OomKill`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OomPlace {
    /// The job's container, where its steps run.
    Job,
    /// The service of this name.
    Service(String),
    /// The job's Docker daemon (`docker: true`), with the containers it
    /// started.
    Docker,
    /// The container of a `runs: container` component, from this image.
    Component(String),
}

impl fmt::Display for OomKill {
    /// For people: `the kernel killed 1 process in the job's container
    /// because the machine ran out of memory`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = match (self.at_least, self.processes) {
            (true, _) => "at least 1 process".to_string(),
            (false, 1) => "1 process".to_string(),
            (false, n) => format!("{n} processes"),
        };
        let place = match &self.place {
            OomPlace::Job => "the job's container".to_string(),
            OomPlace::Service(name) => format!("service {name}"),
            OomPlace::Docker => "the job's Docker daemon or its containers".to_string(),
            OomPlace::Component(image) => format!("the component container from {image}"),
        };
        let why = if self.limit {
            "it reached a memory limit"
        } else {
            "the machine ran out of memory"
        };
        write!(f, "the kernel killed {count} in {place} because {why}")
    }
}

/// One step to run. Its `Debug` shows `secret_env`'s names, never values.
#[derive(Clone, Default)]
pub struct StepSpec {
    /// The step's number in its job, from 1, for [`Leftover::step`].
    pub index: usize,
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
    /// Secrets granted to the step ([`SecretFile`]): written just before
    /// it runs, removed when it ends.
    pub secrets: Vec<SecretFile>,
    /// Stop the step once it has run this long: its processes get SIGTERM,
    /// then SIGKILL after `grace`. `None`: no limit.
    pub timeout: Option<Duration>,
    /// How long a stopped step gets between SIGTERM and SIGKILL.
    pub grace: Duration,
}

/// One secret of a step: a file named after it in `$HOD_SECRETS`, mode
/// 0400, owned by the user steps run as. Its `Debug` shows no value.
#[derive(Debug, Clone)]
pub struct SecretFile {
    /// The secret's name, also its file's name: a variable name, so it is
    /// safe in a path and a shell script.
    pub name: String,
    /// Its value.
    pub value: secrecy::SecretString,
    /// A variable the step also gets the value in; empty for none.
    pub env: String,
}

/// How a step's process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    /// Its exit code; a signal is reported as 128 + its number, or -1 when
    /// unknown.
    pub code: i32,
    /// It ran out of time ([`StepSpec::timeout`]) and was stopped.
    pub timed_out: bool,
}

impl Exit {
    /// An exit with `code`, in time.
    pub fn code(code: i32) -> Exit {
        Exit {
            code,
            timed_out: false,
        }
    }
}

impl std::fmt::Debug for StepSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret_names: Vec<&str> = self.secret_env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("StepSpec")
            .field("script", &self.script)
            .field("dir", &self.dir)
            .field("env", &self.env)
            .field("secret_env", &secret_names)
            .field("secrets", &self.secrets)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// An executor error: the environment couldn't be prepared or a step couldn't
/// be started. A step that runs and fails is not an error; see [`JobEnv::run`].
/// Its message says what failed; the error behind it, if any, is its
/// `source()` (print it with `hod_api::Chain`).
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    kind: ErrorKind,
    message: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

/// Whose fault an executor error is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The job asks for something that can't work, and would fail the same
    /// way again: an image tag its registry doesn't have, an invalid image
    /// reference, a step `dir` outside the workspace, `docker: true` on a
    /// host job. Not a pull the registry refuses: logins are each runner's.
    Config,
    /// The machine failed: Docker isn't there or doesn't answer, a file
    /// couldn't be written. Another attempt, maybe on another runner, may
    /// work.
    Infra,
}

impl Error {
    /// The machine failed (`ErrorKind::Infra`).
    pub fn infra(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Infra,
            message: message.into(),
            source: None,
        }
    }

    /// The job can't work as written (`ErrorKind::Config`).
    pub fn config(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Config,
            message: message.into(),
            source: None,
        }
    }

    /// The machine failed doing `what`, because of `source`.
    pub fn io(what: impl Into<String>, source: std::io::Error) -> Error {
        Error::infra(what).caused_by(source)
    }

    /// The same error, caused by `source`.
    #[must_use]
    pub fn caused_by(self, source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
        Error {
            source: Some(source.into()),
            ..self
        }
    }

    /// This error, as the cause of failing at `what`: of the same kind.
    #[must_use]
    pub fn context(self, what: impl Into<String>) -> Error {
        Error {
            kind: self.kind,
            message: what.into(),
            source: Some(Box::new(self)),
        }
    }

    /// Whose fault it is.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
}

/// Prepares job environments.
pub trait Executor: Send + Sync {
    /// Short description for logs, such as `docker` or `host`.
    fn name(&self) -> &str;

    /// Prepares an environment for one job. `log` receives progress lines,
    /// such as image pulls.
    fn start(&self, job: &JobSpec, log: &mut dyn FnMut(&str)) -> Result<Box<dyn JobEnv>, Error>;

    /// Stops the step the job started as `name` is running, and nothing
    /// else: its environment stays, so the job's `post:` steps can still
    /// run in it. By default, the same as [`Executor::interrupt`].
    fn stop_step(&self, name: &str) {
        self.interrupt(name);
    }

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
    /// `log`, and stops it at its [`StepSpec::timeout`]. Returns how it
    /// exited.
    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<Exit, Error>;

    /// What the services run on, for step cache keys: their names, image
    /// IDs and settings. Empty without services. Not part of
    /// [`JobEnv::identity`], so dependency caches survive a new service
    /// image.
    fn services_identity(&self) -> &str {
        ""
    }

    /// Services that have stopped since the last call, each reported once.
    fn service_exits(&mut self) -> Vec<ServiceExit> {
        Vec::new()
    }

    /// Processes of the job the kernel's OOM killer killed since the last
    /// call, in each of its containers: asked after a step failed, to tell
    /// a step that ran out of memory. Empty where it can't be told (on the
    /// host, on cgroup v1).
    fn oom_kills(&mut self) -> Vec<OomKill> {
        Vec::new()
    }

    /// Why the job's gateway guard isn't running any more, with its last
    /// lines, if it stopped; reported once.
    fn guard_exited(&mut self) -> Option<String> {
        None
    }

    /// Processes that steps left running, such as `server &`: before a
    /// step with secrets, since they can read them. Best effort: a process
    /// that left its step's process group is found only in a container.
    fn leftovers(&mut self) -> Vec<Leftover> {
        Vec::new()
    }

    /// Tears the environment down. Called once, also after failures.
    fn finish(&mut self);

    /// Writes the job's OIDC tokens ([`JobSpec::identity`]): a handle that
    /// works from another thread while a step runs, so tokens are
    /// refreshed under it.
    fn identity_files(&mut self) -> Result<Arc<dyn IdentityFiles>, Error> {
        Err(Error::infra("this executor can't hold OIDC tokens"))
    }

    /// Runs `step` in a container of its own from `image` (a `runs:
    /// container` component), with the job's workspace and mounts, in its
    /// network, as the job's step user or as root. Secrets and identity
    /// files reach it as they reach a step, as do `files` (path, contents:
    /// [`JobEnv::place_file`]), and none of the job's other processes can
    /// see it.
    fn run_component(
        &mut self,
        image: &str,
        root: bool,
        files: &[(&str, &secrecy::SecretString)],
        step: &StepSpec,
        log: &mut dyn FnMut(&str),
    ) -> Result<Exit, Error> {
        let _ = (image, root, files, step, log);
        Err(Error::config(
            "runs: container components need a container job",
        ))
    }

    /// The image ID of `image`, one of [`JobSpec::images`], once pulled.
    fn image_identity(&self, image: &str) -> Option<&str> {
        let _ = image;
        None
    }

    /// Makes an empty directory, readable by the step's user only and kept
    /// with the job's secrets (in memory in containers), for a component to
    /// write the files it exports (`$HOD_EXPORT_FILES`). Returns its path
    /// where steps run.
    fn export_files_dir(&mut self) -> Result<String, Error> {
        Err(Error::infra("this executor can't hold exported files"))
    }

    /// The file `name` a component wrote to [`JobEnv::export_files_dir`],
    /// or `None` if it wrote none.
    fn take_export_file(&mut self, name: &str) -> Result<Option<secrecy::SecretString>, Error> {
        let _ = name;
        Err(Error::infra("this executor can't hold exported files"))
    }

    /// Removes [`JobEnv::export_files_dir`] and what is in it.
    fn clear_export_files(&mut self) {}

    /// Puts `contents` at `path` (`~/` is the step user's home) for the next
    /// step, as that user ([`PLACE_FILE`]).
    fn place_file(&mut self, path: &str, contents: &secrecy::SecretString) -> Result<(), Error> {
        let _ = (path, contents);
        Err(Error::infra("this executor can't place files"))
    }

    /// Removes what [`JobEnv::place_file`] put at `path` and puts back what
    /// was there ([`UNPLACE_FILE`]).
    fn unplace_file(&mut self, path: &str) {
        let _ = path;
    }

    /// The PATH steps start from, which a component's PATH exports go in
    /// front of: the container's own, or this process's on the host.
    fn base_path(&mut self) -> Result<String, Error> {
        Ok(std::env::var("PATH").unwrap_or_else(|_| DEFAULT_PATH.to_string()))
    }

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
        Err(Error::infra("this executor can't copy files in"))
    }

    /// Copies `from`, an absolute path in the environment, to `to` here,
    /// which must not exist yet. Returns `false` if `from` doesn't exist.
    fn copy_out(&mut self, from: &str, to: &Path) -> Result<bool, Error> {
        let _ = (from, to);
        Err(Error::infra("this executor can't copy files out"))
    }
}

/// Writes a step's OIDC tokens where it reads them, from any thread.
pub trait IdentityFiles: Send + Sync {
    /// The directory the step sees its tokens in.
    fn dir(&self) -> String;
    /// Writes `token` as `name`, mode 0400 for the user steps run as,
    /// replacing what was there at once: a reader sees the old token or
    /// the new one, never part of one.
    fn write(&self, name: &str, token: &str) -> Result<(), Error>;
    /// Removes the tokens named.
    fn remove(&self, names: &[String]);
}

/// The shell wrapper: `$1` is the script. stderr is merged into stdout so
/// lines keep their order.
const WRAPPER: &str = "exec 2>&1; if command -v bash >/dev/null 2>&1; then exec bash -eo pipefail -c \"$1\"; else exec sh -e -c \"$1\"; fi";

/// How long to keep reading a step's output after its process has exited.
/// A process it left in the background (`server &`) can hold the pipes open
/// for as long as it runs; the step doesn't wait for it.
const DRAIN: Duration = Duration::from_secs(1);

/// A process an earlier step left running ([`JobEnv::leftovers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// Its process ID, in the job's environment.
    pub pid: u32,
    /// Its command's name, such as `node`.
    pub command: String,
    /// The [`StepSpec::index`] of the step that started it, if known.
    pub step: Option<usize>,
}

/// A process, from a line of `/proc/<pid>/stat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proc {
    pub pid: u32,
    pub pgrp: u32,
    pub comm: String,
}

/// Parses a line of `/proc/<pid>/stat`: `pid (comm) state ppid pgrp …`.
/// The command's name can hold spaces and parentheses, so it ends at the
/// last `)`.
pub(crate) fn parse_stat(line: &str) -> Option<Proc> {
    let (pid, rest) = line.trim_start().split_once(" (")?;
    let (comm, fields) = rest.rsplit_once(") ")?;
    let mut fields = fields.split_whitespace();
    let pgrp = fields.nth(2)?.parse().ok()?;
    Some(Proc {
        pid: pid.parse().ok()?,
        pgrp,
        comm: comm.to_string(),
    })
}

/// What the threads reading a step's process report.
enum Out {
    Line(String),
    Exited(std::io::Result<std::process::ExitStatus>),
}

/// How [`stream`] stops a step that runs out of time.
pub(crate) struct Stop<'a> {
    /// The step's time limit, if any.
    pub timeout: Option<Duration>,
    /// Time between SIGTERM and SIGKILL.
    pub grace: Duration,
    /// Sends the step SIGTERM (`kill` false) or SIGKILL, given its
    /// process's ID.
    pub signal: &'a dyn Fn(u32, bool),
}

impl Stop<'_> {
    /// No time limit.
    pub(crate) fn never() -> Stop<'static> {
        Stop {
            timeout: None,
            grace: Duration::ZERO,
            signal: &|_, _| {},
        }
    }
}

/// The longest line of output: a longer one is cut into lines this long.
pub const MAX_LINE: usize = 64 * 1024;

/// Runs `cmd` with stdout and stderr streamed line by line to `log`, masked
/// by `masker` first, and returns how it exited once it has and its output is read (or [`DRAIN`]
/// has passed since it exited). `stop` stops it if it runs too long;
/// `spawned` gets its process ID, and what it returns is dropped once the
/// process has exited.
pub(crate) fn stream(
    mut cmd: Command,
    masker: &Masker,
    log: &mut dyn FnMut(&str),
    stop: &Stop<'_>,
    spawned: &dyn Fn(u32) -> Box<dyn std::any::Any>,
) -> Result<Exit, Error> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child: Child = cmd
        .spawn()
        .map_err(|e| Error::io(format!("running {program}"), e))?;
    let pid = child.id();
    let guard = spawned(pid);
    let started = Instant::now();
    let (tx, rx) = mpsc::channel::<Out>();
    // Each pipe on a thread of its own, masked on its own.
    fn read_into(r: impl Read + Send + 'static, mask: MaskStream, tx: mpsc::Sender<Out>) {
        thread::spawn(move || {
            read_lines(r, mask, &mut |line| tx.send(Out::Line(line)).is_ok());
        });
    }
    if let Some(r) = child.stdout.take() {
        read_into(r, masker.stream(), tx.clone());
    }
    if let Some(r) = child.stderr.take() {
        read_into(r, masker.stream(), tx.clone());
    }
    thread::spawn(move || {
        let _ = tx.send(Out::Exited(child.wait()));
    });
    // Lines until the process exits and both pipes close; once it has
    // exited, only for a little longer.
    let mut status = None;
    let mut drain_until: Option<Instant> = None;
    // When to send SIGTERM, then SIGKILL, while the process runs.
    let mut term_at = stop.timeout.map(|t| started + t);
    let mut kill_at: Option<Instant> = None;
    let mut timed_out = false;
    loop {
        let wake = [drain_until, term_at, kill_at].into_iter().flatten().min();
        let msg = match wake {
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
        };
        match msg {
            Ok(Out::Line(line)) => log(&line),
            Ok(Out::Exited(s)) => {
                status = Some(s);
                drain_until = Some(Instant::now() + DRAIN);
                term_at = None;
                kill_at = None;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let now = Instant::now();
                if drain_until.is_some_and(|t| now >= t) {
                    break;
                }
                if term_at.is_some_and(|t| now >= t) {
                    term_at = None;
                    timed_out = true;
                    log(&format!(
                        "hod: the step ran out of time ({}): stopping it",
                        human(stop.timeout.unwrap_or_default())
                    ));
                    (stop.signal)(pid, false);
                    kill_at = Some(now + stop.grace);
                } else if kill_at.is_some_and(|t| now >= t) {
                    kill_at = None;
                    (stop.signal)(pid, true);
                }
            }
        }
    }
    drop(guard);
    let status = status
        .ok_or_else(|| Error::infra(format!("waiting for {program}: no exit status")))?
        .map_err(|e| Error::io(format!("waiting for {program}"), e))?;
    Ok(Exit {
        code: exit_code(status),
        timed_out,
    })
}

/// Reads `r` to its end, masking it with `mask` and then sending it to
/// `send` line by line, until `send` returns false. Lines lose their `\n`
/// and any `\r` before it, and are cut at [`MAX_LINE`] bytes, on a
/// character boundary.
fn read_lines(mut r: impl Read, mut mask: MaskStream, send: &mut dyn FnMut(String) -> bool) {
    let mut chunk = vec![0u8; 8192];
    let (mut masked, mut line) = (Vec::new(), Vec::new());
    let mut ended = false;
    while !ended {
        match r.read(&mut chunk) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => {
                mask.finish(&mut masked);
                ended = true;
            }
            Ok(n) => mask.push(&chunk[..n], &mut masked),
        }
        for &b in &masked {
            if b == b'\n' {
                if !send(line_text(&line)) {
                    return;
                }
                line.clear();
                continue;
            }
            line.push(b);
            if line.len() > MAX_LINE {
                // Cut before the character that crosses the limit.
                let mut at = MAX_LINE;
                while at > MAX_LINE - 3 && line[at] & 0xC0 == 0x80 {
                    at -= 1;
                }
                let rest = line.split_off(at);
                if !send(line_text(&line)) {
                    return;
                }
                line = rest;
            }
        }
        masked.clear();
    }
    if !line.is_empty() {
        send(line_text(&line));
    }
}

/// A line's bytes as text, without the `\r`s at its end.
fn line_text(line: &[u8]) -> String {
    let end = line.iter().rposition(|&b| b != b'\r').map_or(0, |i| i + 1);
    String::from_utf8_lossy(&line[..end]).into_owned()
}

/// `d` for people, in whole seconds: `1h30m`, `90s` reads `1m30s`.
fn human(d: Duration) -> String {
    let mut secs = d.as_secs().max(1);
    let mut out = String::new();
    for (unit, size) in [("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)] {
        if secs >= size {
            out.push_str(&format!("{}{unit}", secs / size));
            secs %= size;
        }
    }
    out
}

/// Nothing to drop: for [`stream`]'s `spawned` when there is nothing to
/// register.
pub(crate) fn nothing(_: u32) -> Box<dyn std::any::Any> {
    Box::new(())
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
        return Err(Error::config(format!(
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
            secret_env: vec![("GIT_CONFIG_VALUE_0".into(), "Bearer hod_job_secret".into())],
            ..Default::default()
        };
        let debug = format!("{step:?}");
        assert!(debug.contains("GIT_CONFIG_VALUE_0"), "{debug}");
        assert!(!debug.contains("hod_job_secret"), "{debug}");
    }

    #[test]
    fn stream_merges_output_and_reports_exit_code() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out; echo err >&2; printf 'no newline'; exit 3"]);
        let mut lines = Vec::new();
        let exit = stream(
            cmd,
            &Masker::default(),
            &mut |l| lines.push(l.to_string()),
            &Stop::never(),
            &nothing,
        )
        .unwrap();
        assert_eq!(exit, Exit::code(3));
        lines.sort();
        assert_eq!(lines, ["err", "no newline", "out"]);
    }

    fn lines_of(script: &str, masker: &Masker) -> Vec<String> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        let mut lines = Vec::new();
        stream(
            cmd,
            masker,
            &mut |l| lines.push(l.to_string()),
            &Stop::never(),
            &nothing,
        )
        .unwrap();
        lines
    }

    #[test]
    fn a_secret_is_masked_however_the_process_writes_it() {
        let m = Masker::new(["s3cret-token"]);
        // Split over two writes, with a pause between; on stderr; CRLF.
        let lines = lines_of(
            "printf 'a s3cr'; sleep 0.2; printf 'et-token b\n'; echo 's3cret-token' >&2; printf 'x s3cret-token\r\n'",
            &m,
        );
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(sorted, ["***", "a *** b", "x ***"], "{lines:?}");
    }

    #[test]
    fn a_long_line_is_cut_after_it_is_masked() {
        let m = Masker::new(["s3cret-token"]);
        // The secret straddles the cut: masking comes first.
        let pad = MAX_LINE - 8;
        let lines = lines_of(
            &format!("head -c {pad} /dev/zero | tr '\\0' a; echo s3cret-token-end"),
            &m,
        );
        assert_eq!(lines.len(), 1, "masked first, so it fits again");
        assert!(lines[0].ends_with("a***-end"), "{}", &lines[0][pad - 5..]);
        let lines = lines_of(
            &format!("head -c {} /dev/zero | tr '\\0' a; echo", 2 * MAX_LINE + 10),
            &Masker::default(),
        );
        let lens: Vec<usize> = lines.iter().map(String::len).collect();
        assert_eq!(lens, [MAX_LINE, MAX_LINE, 10]);
        // A character is never cut in two.
        let lines = lines_of(
            &format!(
                "head -c {} /dev/zero | tr '\\0' a; printf 'ééé\n'",
                MAX_LINE - 1
            ),
            &Masker::default(),
        );
        assert!(
            lines.iter().all(|l| !l.contains('\u{fffd}')),
            "{:?}",
            lines.iter().map(String::len).collect::<Vec<_>>()
        );
        assert_eq!(lines.concat().chars().filter(|&c| c == 'é').count(), 3);
    }

    #[test]
    fn a_step_does_not_wait_for_what_it_left_running() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo started"]);
        let mut lines = Vec::new();
        let t = Instant::now();
        let exit = stream(
            cmd,
            &Masker::default(),
            &mut |l| lines.push(l.to_string()),
            &Stop::never(),
            &nothing,
        )
        .unwrap();
        assert_eq!(exit, Exit::code(0));
        assert_eq!(lines, ["started"]);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn a_step_that_runs_out_of_time_is_stopped() {
        use rustix::process::{Pid, Signal};
        use std::sync::Mutex;
        let mut cmd = Command::new("sh");
        // Ignores SIGTERM, so only SIGKILL ends it.
        cmd.args(["-c", "trap '' TERM; echo started; sleep 30"]);
        let sent = Mutex::new(Vec::new());
        let signal = |pid: u32, kill: bool| {
            sent.lock().unwrap().push(kill);
            let sig = if kill { Signal::KILL } else { Signal::TERM };
            let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
            let _ = rustix::process::kill_process(pid, sig);
        };
        let stop = Stop {
            timeout: Some(Duration::from_millis(300)),
            grace: Duration::from_millis(300),
            signal: &signal,
        };
        let mut lines = Vec::new();
        let t = Instant::now();
        let exit = stream(
            cmd,
            &Masker::default(),
            &mut |l| lines.push(l.to_string()),
            &stop,
            &nothing,
        )
        .unwrap();
        assert!(exit.timed_out, "{exit:?}");
        assert_eq!(exit.code, 128 + Signal::KILL.as_raw());
        assert_eq!(*sent.lock().unwrap(), [false, true]);
        assert_eq!(lines[0], "started");
        assert!(
            lines[1].starts_with("hod: the step ran out of time (1s)"),
            "{lines:?}"
        );
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn parses_proc_stat_lines() {
        let p = parse_stat("42 (my (odd) cmd) S 1 40 40 0 -1").unwrap();
        assert_eq!((p.pid, p.pgrp, p.comm.as_str()), (42, 40, "my (odd) cmd"));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat(""), None);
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
