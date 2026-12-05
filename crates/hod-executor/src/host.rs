//! Jobs directly on this machine.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};

use crate::{
    Error, Executor, Exit, IdentityFiles, JobEnv, JobSpec, Leftover, Masker, Proc, SecretFile,
    StepSpec, Stop, WRAPPER, join_dir, parse_stat, stream,
};

/// The process groups of running host steps, with their job's name. Each
/// step runs in a group of its own, so it can be stopped with everything
/// it started; a terminal's Ctrl-C then doesn't reach it, so
/// [`Host::interrupt_all`] passes cancels on.
static GROUPS: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

/// Sends `pgid`'s whole process group SIGTERM, or SIGKILL with `kill`.
/// Groups 0 and 1 are refused: kill(2) reads them as this process's own
/// group and as every process it may signal.
fn signal_group(pgid: u32, kill: bool) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        // A group ID past i32 can't exist.
        let Some(pgid) = i32::try_from(pgid).ok().and_then(Pid::from_raw) else {
            return;
        };
        if pgid.is_init() {
            return;
        }
        let sig = if kill { Signal::KILL } else { Signal::TERM };
        let _ = kill_process_group(pgid, sig);
    }
    #[cfg(not(unix))]
    let _ = (pgid, kill);
}

/// Unregisters a step's group when dropped.
struct Registered(u32);

impl Drop for Registered {
    fn drop(&mut self) {
        let mut groups = GROUPS.lock().unwrap_or_else(|e| e.into_inner());
        groups.retain(|(_, g)| *g != self.0);
    }
}

/// Runs steps on this machine, in the job's workspace, with the user's own
/// environment plus the step's. There is no isolation beyond the separate
/// workspace directory.
#[derive(Debug, Clone, Default)]
pub struct Host;

impl Host {
    /// The host executor.
    pub fn new() -> Self {
        Host
    }

    /// Passes a cancel on to every running host step: SIGTERM, or SIGKILL
    /// with `kill` (a second Ctrl-C). For the CLI's signal handler.
    pub fn interrupt_all(kill: bool) {
        let groups: Vec<u32> = GROUPS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, g)| *g)
            .collect();
        for g in groups {
            signal_group(g, kill);
        }
    }

    /// This machine's OS label, as used in `runs-on`: `linux`, `macos` or `windows`.
    pub fn os_label() -> &'static str {
        match std::env::consts::OS {
            "macos" => "macos",
            "windows" => "windows",
            _ => "linux",
        }
    }

    /// This machine's architecture label: `amd64` or `arm64`, else Rust's name.
    pub fn arch_label() -> &'static str {
        match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        }
    }
}

impl Executor for Host {
    fn name(&self) -> &str {
        "host"
    }

    fn start(&self, job: &JobSpec, _log: &mut dyn FnMut(&str)) -> Result<Box<dyn JobEnv>, Error> {
        if job.docker {
            return Err(Error::config("docker: true needs a container job"));
        }
        if !job.services.is_empty() {
            return Err(Error::config("services need a container job"));
        }
        if job.guard.is_some() {
            return Err(Error::config(
                "guards need a container job: on the host there is no network of the job's own to guard",
            ));
        }
        Ok(Box::new(HostEnv {
            name: job.name.clone(),
            groups: Vec::new(),
            workspace: job.workspace.clone(),
            secrets: job.secrets.clone(),
            identity_dir: job.identity.clone(),
            hide_env: job.hide_env.clone(),
            masker: job.masker.clone(),
            identity: format!("host:{}/{}", Host::os_label(), Host::arch_label()),
        }))
    }

    /// Stops the job's running step: SIGTERM to its process group, then
    /// SIGKILL to what is still there after [`INTERRUPT_GRACE`], as Docker
    /// does inside a container. A step that ignores SIGTERM doesn't outlive
    /// a job timeout (bug sweep 2026-11-29, #21).
    fn interrupt(&self, name: &str) {
        interrupt_with_grace(name, INTERRUPT_GRACE);
    }
}

/// How long an interrupted step gets between SIGTERM and SIGKILL, on the
/// host and in a job's container: the server's default cancel grace
/// (execution.md, section 6). Fixed: a server configured with another
/// grace doesn't change it.
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(10);

/// [`Host::interrupt`] with `grace` before SIGKILL. Only groups still
/// registered under `name` then get it: a step that ended has left.
fn interrupt_with_grace(name: &str, grace: Duration) {
    let groups = groups_of(name);
    for &g in &groups {
        signal_group(g, false);
    }
    if groups.is_empty() {
        return;
    }
    let name = name.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(grace);
        for g in groups_of(&name).into_iter().filter(|g| groups.contains(g)) {
            signal_group(g, true);
        }
    });
}

/// The process groups of `name`'s running steps.
fn groups_of(name: &str) -> Vec<u32> {
    GROUPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, g)| *g)
        .collect()
}

struct HostEnv {
    name: String,
    /// The process groups of the steps it ran, with each step's index: what
    /// they left running in the background is stopped when the job ends
    /// ([`JobEnv::finish`]).
    groups: Vec<(usize, u32)>,
    workspace: PathBuf,
    /// Where steps' secrets are written ([`JobSpec::secrets`]).
    secrets: Option<PathBuf>,
    /// Where steps' OIDC tokens are written ([`JobSpec::identity`]).
    identity_dir: Option<PathBuf>,
    /// Variables steps don't inherit ([`JobSpec::hide_env`]).
    hide_env: Vec<String>,
    /// Masks the job's secrets in its steps' output ([`JobSpec::masker`]).
    masker: Masker,
    identity: String,
}

/// Writes OIDC tokens into the job's directory on the host.
struct HostIdentity(PathBuf);

impl IdentityFiles for HostIdentity {
    fn dir(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, token: &str) -> Result<(), Error> {
        let path = self.0.join(name);
        let new = self.0.join(format!("{name}.new"));
        let _ = std::fs::remove_file(&new);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o400);
        opts.open(&new)
            .and_then(|mut f| std::io::Write::write_all(&mut f, token.as_bytes()))
            // Renamed over it: a reader never sees half a token.
            .and_then(|()| std::fs::rename(&new, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&new);
                Error::io(format!("writing OIDC token {name}"), e)
            })
    }

    fn remove(&self, names: &[String]) {
        for n in names {
            let _ = std::fs::remove_file(self.0.join(n));
        }
    }
}

impl HostEnv {
    /// Where components write the files they export: in the job's private
    /// secrets directory.
    fn export_dir(&self) -> Result<PathBuf, Error> {
        self.secrets
            .as_ref()
            .map(|d| d.join(".exports"))
            .ok_or_else(|| Error::infra("the job has no secrets directory"))
    }
}

/// A step's secret files, removed when it is dropped.
struct WrittenSecrets(Vec<PathBuf>);

impl WrittenSecrets {
    /// Writes each secret to `dir/<name>`, mode 0400.
    fn write(dir: &Path, secrets: &[SecretFile]) -> Result<WrittenSecrets, Error> {
        let mut out = WrittenSecrets(Vec::new());
        for s in secrets {
            let path = dir.join(&s.name);
            // A file a crashed step left behind would be read-only.
            let _ = std::fs::remove_file(&path);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o400);
            let written = opts.open(&path).and_then(|mut f| {
                std::io::Write::write_all(&mut f, s.value.expose_secret().as_bytes())
            });
            out.0.push(path);
            written.map_err(|e| Error::io(format!("writing secret {}", s.name), e))?;
        }
        Ok(out)
    }
}

impl Drop for WrittenSecrets {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl JobEnv for HostEnv {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn export_files_dir(&mut self) -> Result<String, Error> {
        let dir = self.export_dir()?;
        let _ = std::fs::remove_dir_all(&dir);
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)
            .map_err(|e| Error::io(dir.display().to_string(), e))?;
        Ok(dir.to_string_lossy().into_owned())
    }

    fn take_export_file(&mut self, name: &str) -> Result<Option<SecretString>, Error> {
        let path = self.export_dir()?.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(Error::config(format!(
                    "{name} is a link; write the file's content to $HOD_EXPORT_FILES/{name}"
                )));
            }
            // As on Docker (`[ -f ]`): a FIFO would block the read forever.
            Ok(m) if !m.is_file() => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => {}
        }
        match std::fs::read_to_string(&path) {
            Ok(s) => Ok(Some(SecretString::from(s))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(format!("reading {name}"), e)),
        }
    }

    fn clear_export_files(&mut self) {
        if let Ok(dir) = self.export_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn place_file(&mut self, path: &str, contents: &SecretString) -> Result<(), Error> {
        use std::io::Write;
        let mut child = Command::new("sh")
            .args(["-c", crate::PLACE_FILE, "hod-place", path])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::io(format!("placing {path}"), e))?;
        let written = child
            .stdin
            .take()
            .map(|mut w| w.write_all(contents.expose_secret().as_bytes()));
        let out = child
            .wait_with_output()
            .map_err(|e| Error::io(format!("placing {path}"), e))?;
        if out.status.success() && !matches!(written, Some(Err(_))) {
            return Ok(());
        }
        Err(Error::infra(format!(
            "placing {path}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }

    fn unplace_file(&mut self, path: &str) {
        let _ = Command::new("sh")
            .args(["-c", crate::UNPLACE_FILE, "hod-unplace", path])
            .stdin(Stdio::null())
            .output();
    }

    fn identity_files(&mut self) -> Result<Arc<dyn IdentityFiles>, Error> {
        match &self.identity_dir {
            Some(dir) => Ok(Arc::new(HostIdentity(dir.clone()))),
            None => Err(Error::infra("the job has no OIDC token directory")),
        }
    }

    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<Exit, Error> {
        let dir = join_dir(&self.workspace, &step.dir)?;
        if !dir.is_dir() {
            return Err(Error::config(format!(
                "dir {:?} doesn't exist in the workspace",
                step.dir
            )));
        }
        let _written = match (&self.secrets, step.secrets.is_empty()) {
            (_, true) => None,
            (Some(secrets), false) => Some(WrittenSecrets::write(secrets, &step.secrets)?),
            (None, false) => return Err(Error::infra("the job has no secrets directory")),
        };
        let mut cmd = Command::new("sh");
        for k in &self.hide_env {
            cmd.env_remove(k);
        }
        cmd.args(["-c", WRAPPER, "hod-step", &step.script])
            .current_dir(dir)
            .envs(step.env.iter().cloned())
            .envs(step.secret_env.iter().cloned());
        for s in step.secrets.iter().filter(|s| !s.env.is_empty()) {
            cmd.env(&s.env, s.value.expose_secret());
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let stop = Stop {
            timeout: step.timeout,
            grace: step.grace,
            signal: &|pid, kill| signal_group(pid, kill),
        };
        let name = self.name.clone();
        let spawned = std::cell::Cell::new(None);
        let register = |pid: u32| -> Box<dyn std::any::Any> {
            spawned.set(Some(pid));
            GROUPS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((name.clone(), pid));
            Box::new(Registered(pid))
        };
        let exit = stream(cmd, &self.masker, log, &stop, &register);
        self.groups.extend(spawned.get().map(|g| (step.index, g)));
        exit
    }

    fn leftovers(&mut self) -> Vec<Leftover> {
        let groups: std::collections::HashMap<u32, usize> =
            self.groups.iter().map(|&(i, g)| (g, i)).collect();
        processes()
            .into_iter()
            .filter_map(|p| {
                let step = *groups.get(&p.pgrp)?;
                Some(Leftover {
                    pid: p.pid,
                    command: p.comm,
                    step: Some(step),
                })
            })
            .collect()
    }

    /// Each step runs in a process group of its own, which a signal to the
    /// job's process group doesn't reach: end what the steps left running.
    fn finish(&mut self) {
        for (_, g) in self.groups.drain(..) {
            signal_group(g, true);
        }
    }
}

/// This machine's processes: from `/proc` on Linux, else from `ps`.
fn processes() -> Vec<Proc> {
    if let Ok(dir) = std::fs::read_dir("/proc") {
        return dir
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            })
            .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
            .filter_map(|l| parse_stat(&l))
            .collect();
    }
    let Ok(out) = Command::new("ps")
        .args(["-A", "-o", "pid=,pgid=,comm="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some(Proc {
                pid: f.next()?.parse().ok()?,
                pgrp: f.next()?.parse().ok()?,
                // macOS prints the executable's path; /proc has its name.
                comm: {
                    let comm = f.collect::<Vec<_>>().join(" ");
                    comm.rsplit('/').next().unwrap_or_default().to_string()
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_in_workspace_with_env_and_strict_shell() {
        let ws = std::env::temp_dir().join(format!("hod-host-test-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        let job = JobSpec {
            name: "t".into(),
            image: String::new(),
            workspace: ws.clone(),
            git_dir: None,
            docker: false,
            ..Default::default()
        };
        let mut env = Host.start(&job, &mut |_| {}).unwrap();
        let mut lines = Vec::new();
        let step = StepSpec {
            script: "pwd; echo \"$GREETING\"\nfalse\necho unreachable".into(),
            dir: "sub".into(),
            env: vec![("GREETING".into(), "hi".into())],
            ..Default::default()
        };
        let exit = env.run(&step, &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(exit, Exit::code(1), "errexit stops at false: {lines:?}");
        assert!(lines[0].ends_with("/sub"), "{lines:?}");
        assert_eq!(lines[1..], ["hi"]);
        std::fs::remove_dir_all(ws).unwrap();
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod stop_tests {
    use super::*;
    use rustix::process::Signal;
    use std::time::{Duration, Instant};

    fn env(name: &str) -> (Box<dyn JobEnv>, PathBuf) {
        let ws = std::env::temp_dir().join(format!("hod-host-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&ws).unwrap();
        let job = JobSpec {
            name: name.into(),
            image: String::new(),
            workspace: ws.clone(),
            git_dir: None,
            docker: false,
            ..Default::default()
        };
        (Host.start(&job, &mut |_| {}).unwrap(), ws)
    }

    #[test]
    fn a_timeout_stops_the_step_and_what_it_started() {
        let (mut env, ws) = env("timeout");
        let step = StepSpec {
            // The child would outlive the shell if only the shell were
            // signalled.
            script: "sleep 30 & echo $! > child; wait".into(),
            timeout: Some(Duration::from_millis(500)),
            grace: Duration::from_secs(1),
            ..Default::default()
        };
        let t = Instant::now();
        let exit = env.run(&step, &mut |_| {}).unwrap();
        assert!(exit.timed_out, "{exit:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        let child: i32 = std::fs::read_to_string(ws.join("child"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !crate::process_alive(child),
            "the step's child was stopped too"
        );
        std::fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn interrupting_a_job_stops_its_running_step() {
        let (mut env, ws) = env("interrupt");
        let stopper = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            Host.interrupt("interrupt");
        });
        let step = StepSpec {
            script: "sleep 30".into(),
            ..Default::default()
        };
        let t = Instant::now();
        let exit = env.run(&step, &mut |_| {}).unwrap();
        stopper.join().unwrap();
        assert_eq!(exit.code, 128 + Signal::TERM.as_raw());
        assert!(!exit.timed_out);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(GROUPS.lock().unwrap().iter().all(|(n, _)| n != "interrupt"));
        std::fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn a_step_that_ignores_sigterm_is_killed_after_the_grace() {
        let (mut env, ws) = env("stubborn");
        let stopper = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            interrupt_with_grace("stubborn", Duration::from_millis(500));
        });
        let step = StepSpec {
            script: "trap '' TERM; sleep 30".into(),
            ..Default::default()
        };
        let t = Instant::now();
        let exit = env.run(&step, &mut |_| {}).unwrap();
        stopper.join().unwrap();
        assert_eq!(exit.code, 128 + Signal::KILL.as_raw());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        std::fs::remove_dir_all(ws).unwrap();
    }

    /// The runner's job process on a cancel: its supervisor's SIGKILL never
    /// reaches the steps' own groups, so it kills them itself (bug sweep
    /// 2026-11-29, #22). Signals every host step of this process: nextest
    /// runs each test in a process of its own.
    #[test]
    fn a_cancel_kills_host_steps_that_ignore_sigterm() {
        let (mut env, ws) = env("cancelled");
        let stopper = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            crate::signals::stop_host_steps(Duration::from_millis(500));
        });
        let step = StepSpec {
            script: "trap '' TERM; sleep 30".into(),
            ..Default::default()
        };
        let t = Instant::now();
        let exit = env.run(&step, &mut |_| {}).unwrap();
        stopper.join().unwrap();
        assert_eq!(exit.code, 128 + Signal::KILL.as_raw());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        std::fs::remove_dir_all(ws).unwrap();
    }
}
