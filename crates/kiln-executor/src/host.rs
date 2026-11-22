//! Jobs directly on this machine.

use std::path::PathBuf;
use std::process::Command;

use crate::{Error, Executor, JobEnv, JobSpec, StepSpec, WRAPPER, join_dir, stream};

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
            return Err(Error("docker: true needs a container job".into()));
        }
        Ok(Box::new(HostEnv {
            workspace: job.workspace.clone(),
            identity: format!("host:{}/{}", Host::os_label(), Host::arch_label()),
        }))
    }
}

struct HostEnv {
    workspace: PathBuf,
    identity: String,
}

impl JobEnv for HostEnv {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<i32, Error> {
        let dir = join_dir(&self.workspace, &step.dir)?;
        if !dir.is_dir() {
            return Err(Error(format!(
                "dir {:?} doesn't exist in the workspace",
                step.dir
            )));
        }
        let mut cmd = Command::new("sh");
        cmd.args(["-c", WRAPPER, "kiln-step", &step.script])
            .current_dir(dir)
            .envs(step.env.iter().cloned())
            .envs(step.secret_env.iter().cloned());
        stream(cmd, log)
    }

    fn finish(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_in_workspace_with_env_and_strict_shell() {
        let ws = std::env::temp_dir().join(format!("kiln-host-test-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        let job = JobSpec {
            name: "t".into(),
            image: String::new(),
            workspace: ws.clone(),
            git_dir: None,
            docker: false,
        };
        let mut env = Host.start(&job, &mut |_| {}).unwrap();
        let mut lines = Vec::new();
        let step = StepSpec {
            script: "pwd; echo \"$GREETING\"\nfalse\necho unreachable".into(),
            dir: "sub".into(),
            env: vec![("GREETING".into(), "hi".into())],
            secret_env: vec![],
        };
        let code = env.run(&step, &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(code, 1, "errexit stops at false: {lines:?}");
        assert!(lines[0].ends_with("/sub"), "{lines:?}");
        assert_eq!(lines[1..], ["hi"]);
        std::fs::remove_dir_all(ws).unwrap();
    }
}
