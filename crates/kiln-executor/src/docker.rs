//! Jobs in Docker containers, through the `docker` CLI.

use std::process::{Command, Stdio};

use crate::{Error, Executor, JobEnv, JobSpec, StepSpec, WORKSPACE, WRAPPER, join_dir, stream};

/// Runs each job in a container from its image: one container per job, kept
/// alive while its steps run with `docker exec`, then removed.
#[derive(Debug, Clone)]
pub struct Docker {
    program: String,
    network: Option<String>,
}

impl Default for Docker {
    fn default() -> Self {
        Docker {
            program: "docker".into(),
            network: None,
        }
    }
}

impl Docker {
    /// Uses the `docker` CLI on `PATH`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches job containers to this Docker network (`docker run --network`),
    /// such as `host` where the default bridge network has no outside access.
    pub fn with_network(mut self, network: Option<String>) -> Self {
        self.network = network.filter(|n| !n.is_empty());
        self
    }

    /// Removes every container this process started. Running steps in them
    /// end at once; used to cancel a run.
    pub fn remove_own_containers(&self) {
        let filter = format!("label=dev.kiln.pid={}", std::process::id());
        if let Ok(ids) = self.output(&["ps", "--all", "--quiet", "--filter", &filter]) {
            let ids: Vec<&str> = ids.split_whitespace().collect();
            if !ids.is_empty() {
                let mut args = vec!["rm", "--force"];
                args.extend(ids);
                let _ = self.output(&args);
            }
        }
    }

    /// For tests that need Docker: whether it answers. When it doesn't,
    /// prints a skip note, or panics if `KILN_REQUIRE_DOCKER` is set, so CI
    /// can't pass on tests that never ran.
    pub fn available_for_tests() -> bool {
        if Docker::new().available() {
            return true;
        }
        if std::env::var_os("KILN_REQUIRE_DOCKER").is_some_and(|v| !v.is_empty()) {
            panic!("KILN_REQUIRE_DOCKER is set, but Docker isn't available");
        }
        eprintln!("skipping: Docker isn't available");
        false
    }

    /// Whether the Docker daemon answers.
    pub fn available(&self) -> bool {
        Command::new(&self.program)
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn output(&self, args: &[&str]) -> Result<String, Error> {
        let out = Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error(format!("running docker: {e} (is Docker installed?)")))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(Error(format!("docker {}: {}", args[0], err.trim())))
        }
    }

    /// The image's ID, pulling it first if it isn't present.
    fn image_id(&self, image: &str, log: &mut dyn FnMut(&str)) -> Result<String, Error> {
        if let Ok(id) = self.output(&["image", "inspect", "--format", "{{.Id}}", image]) {
            return Ok(id);
        }
        log(&format!("pulling {image}"));
        let mut cmd = Command::new(&self.program);
        cmd.args(["pull", "--quiet", image]);
        let mut pull_log = Vec::new();
        let code = stream(cmd, &mut |l| pull_log.push(l.to_string()))?;
        if code != 0 {
            return Err(Error(format!(
                "pulling {image} failed: {}",
                pull_log.join("; ")
            )));
        }
        self.output(&["image", "inspect", "--format", "{{.Id}}", image])
    }
}

impl Executor for Docker {
    fn name(&self) -> &str {
        "docker"
    }

    fn start(&self, job: &JobSpec, log: &mut dyn FnMut(&str)) -> Result<Box<dyn JobEnv>, Error> {
        if job.image.is_empty() {
            return Err(Error("the docker executor needs an image".into()));
        }
        let id = self.image_id(&job.image, log)?;
        // A stale container from an interrupted run with the same name.
        let _ = self.output(&["rm", "--force", &job.name]);
        let workspace = format!("{}:{WORKSPACE}", job.workspace.display());
        let mut args: Vec<String> = vec![
            "run".into(),
            "--detach".into(),
            "--name".into(),
            job.name.clone(),
            "--label".into(),
            "dev.kiln.job=true".into(),
            "--label".into(),
            format!("dev.kiln.pid={}", std::process::id()),
            "--volume".into(),
            workspace,
            "--workdir".into(),
            WORKSPACE.into(),
            "--entrypoint".into(),
            "sh".into(),
        ];
        if let Some(network) = &self.network {
            args.extend(["--network".into(), network.clone()]);
        }
        if let Some(git) = &job.git_dir {
            args.extend([
                "--volume".into(),
                format!("{}:{WORKSPACE}/.git:ro", git.display()),
            ]);
        }
        // Keep the container alive until it is removed; exit at once on TERM.
        args.extend([
            job.image.clone(),
            "-c".into(),
            "trap 'exit 0' TERM; while :; do sleep 3600 & wait; done".into(),
        ]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.output(&refs)
            .map_err(|e| Error(format!("starting a container from {}: {e}", job.image)))?;
        Ok(Box::new(Container {
            docker: self.clone(),
            name: job.name.clone(),
            identity: id,
            finished: false,
        }))
    }
}

struct Container {
    docker: Docker,
    name: String,
    identity: String,
    finished: bool,
}

impl JobEnv for Container {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<i32, Error> {
        let dir = join_dir(std::path::Path::new(WORKSPACE), &step.dir)?;
        let mut cmd = Command::new(&self.docker.program);
        cmd.arg("exec").arg("--workdir").arg(&dir);
        for (k, v) in &step.env {
            cmd.arg("--env").arg(format!("{k}={v}"));
        }
        cmd.args([&self.name, "sh", "-c", WRAPPER, "kiln-step", &step.script]);
        stream(cmd, log)
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        // With rootful Docker, files the steps wrote belong to root; hand them
        // back so the engine can delete the workspace. Harmless when rootless.
        #[cfg(unix)]
        {
            // SAFETY: getuid and getgid can't fail and have no preconditions.
            let (uid, gid) = unsafe { (libc_getuid(), libc_getgid()) };
            let _ = self.docker.output(&[
                "exec",
                "--user",
                "0",
                &self.name,
                "chown",
                "-R",
                &format!("{uid}:{gid}"),
                WORKSPACE,
            ]);
        }
        let _ = self.docker.output(&["rm", "--force", &self.name]);
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
    #[link_name = "getgid"]
    fn libc_getgid() -> u32;
}
