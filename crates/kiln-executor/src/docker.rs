//! Jobs in Docker containers, through the `docker` CLI.
//!
//! A job with `docker: true` also gets a Docker daemon of its own
//! (ADR-0012): a privileged `docker:dind` sidecar container. The job
//! container joins the sidecar's network namespace, and both mount the
//! workspace at [`WORKSPACE`] and one volume at `/tmp`, so what the job starts
//! through the daemon sees the same paths and `127.0.0.1` as the job.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{Error, Executor, JobEnv, JobSpec, StepSpec, WORKSPACE, WRAPPER, join_dir, stream};

/// The default image of a job's Docker daemon: the same Docker version as
/// the CLI in Kiln's own image.
pub const DIND_IMAGE: &str = "docker:29.9.2-dind";

/// Where a `docker: true` job reaches its daemon: the loopback of the network
/// namespace it shares with the sidecar, so nothing outside the job can.
pub const DOCKER_HOST: &str = "tcp://127.0.0.1:2375";

/// How long a job's Docker daemon may take to answer.
const DAEMON_START: Duration = Duration::from_secs(60);

/// Runs each job in a container from its image: one container per job, kept
/// alive while its steps run with `docker exec`, then removed.
#[derive(Debug, Clone)]
pub struct Docker {
    program: String,
    network: Option<String>,
    dind_image: String,
    allow_dind: bool,
}

impl Default for Docker {
    fn default() -> Self {
        Docker {
            program: "docker".into(),
            network: None,
            dind_image: DIND_IMAGE.into(),
            allow_dind: true,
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

    /// Uses this image for the Docker daemons of `docker: true` jobs instead
    /// of [`DIND_IMAGE`]. It must be a `docker:dind` image or work like one.
    pub fn with_dind_image(mut self, image: Option<String>) -> Self {
        if let Some(image) = image.filter(|i| !i.is_empty()) {
            self.dind_image = image;
        }
        self
    }

    /// Refuses `docker: true` jobs when `allow` is false: a runner that
    /// wasn't started with `--allow-docker` never runs privileged containers,
    /// even if the server assigns it such a job.
    pub fn with_dind_allowed(mut self, allow: bool) -> Self {
        self.allow_dind = allow;
        self
    }

    /// Removes every container this process started, with their anonymous
    /// volumes, then the volumes and networks it created for them. Running
    /// steps end at once; used to cancel a run.
    pub fn remove_own_containers(&self) {
        let own = format!("label=dev.kiln.pid={}", std::process::id());
        if let Some(ids) = self.own_containers()
            && !ids.is_empty()
        {
            let mut args = vec!["rm", "--force", "--volumes"];
            args.extend(ids.iter().map(String::as_str));
            let _ = self.output(&args);
        }
        for kind in ["volume", "network"] {
            if let Ok(names) = self.output(&[kind, "ls", "--quiet", "--filter", &own]) {
                for name in names.split_whitespace() {
                    let _ = self.output(&[kind, "rm", name]);
                }
            }
        }
    }

    /// Removes this process's containers like [`Docker::remove_own_containers`],
    /// then waits up to `timeout` until Docker has finished removing them:
    /// `docker rm` from another thread may still be in progress. Returns
    /// whether none are left.
    pub fn remove_own_containers_and_wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.remove_own_containers();
            if self.own_containers().is_some_and(|ids| ids.is_empty()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// IDs of the containers this process started, or `None` if Docker
    /// didn't answer.
    fn own_containers(&self) -> Option<Vec<String>> {
        let filter = format!("label=dev.kiln.pid={}", std::process::id());
        let ids = self
            .output(&["ps", "--all", "--quiet", "--filter", &filter])
            .ok()?;
        Some(ids.split_whitespace().map(String::from).collect())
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

    /// A docker CLI command, in a process group of its own: signals meant
    /// for the job (a terminal's Ctrl-C, the runner stopping it) don't reach
    /// it. The CLI can exit 0 on SIGTERM, which would look like a step that
    /// passed; a job's containers are stopped by removing them instead
    /// ([`Docker::remove_own_containers`]).
    fn cli(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd
    }

    /// Whether the Docker daemon answers.
    pub fn available(&self) -> bool {
        self.cli()
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn output(&self, args: &[&str]) -> Result<String, Error> {
        let out = self
            .cli()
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
        let mut cmd = self.cli();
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

    /// Runs a docker command built from owned arguments.
    fn output_owned(&self, args: &[String]) -> Result<String, Error> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.output(&refs)
    }

    /// A volume holding the dind image's `docker` CLI, made once per image
    /// and kept between jobs. Job containers mount the binary from it, so
    /// their images don't need Docker installed.
    fn cli_volume(&self, dind_id: &str) -> Result<String, Error> {
        let short = dind_id.trim_start_matches("sha256:");
        let volume = format!("kiln-docker-cli-{}", &short[..short.len().min(12)]);
        let have = self
            .output(&[
                "volume",
                "inspect",
                "--format",
                "{{index .Labels \"dev.kiln.ready\"}}",
                &volume,
            ])
            .is_ok_and(|l| l == "true");
        if have {
            return Ok(volume);
        }
        // Copy into a fresh volume, then mark it ready, so an interrupted copy
        // is never used.
        let _ = self.output(&["volume", "rm", "--force", &volume]);
        let staging = format!("{volume}-{}", std::process::id());
        let _ = self.output(&["volume", "rm", "--force", &staging]);
        self.output(&[
            "volume",
            "create",
            "--label",
            "dev.kiln.cache=docker-cli",
            &staging,
        ])?;
        let copy = self.output(&[
            "run",
            "--rm",
            "--entrypoint",
            "cp",
            "--volume",
            &format!("{staging}:/out"),
            &self.dind_image,
            "/usr/local/bin/docker",
            "/out/docker",
        ]);
        if let Err(e) = copy {
            let _ = self.output(&["volume", "rm", "--force", &staging]);
            return Err(Error(format!(
                "copying the docker CLI out of {}: {e}",
                self.dind_image
            )));
        }
        // Volumes can't be renamed: copy once more into the final name.
        let result = self
            .output(&[
                "volume",
                "create",
                "--label",
                "dev.kiln.cache=docker-cli",
                "--label",
                "dev.kiln.ready=true",
                &volume,
            ])
            .and_then(|_| {
                self.output(&[
                    "run",
                    "--rm",
                    "--entrypoint",
                    "cp",
                    "--volume",
                    &format!("{staging}:/in:ro"),
                    "--volume",
                    &format!("{volume}:/out"),
                    &self.dind_image,
                    "/in/docker",
                    "/out/docker",
                ])
            });
        let _ = self.output(&["volume", "rm", "--force", &staging]);
        if let Err(e) = result {
            let _ = self.output(&["volume", "rm", "--force", &volume]);
            return Err(e);
        }
        Ok(volume)
    }

    /// Starts a job's Docker daemon: the sidecar container `<job>-dind` on
    /// its own network, and waits until it answers.
    fn start_daemon(
        &self,
        job: &JobSpec,
        res: &mut Resources,
        log: &mut dyn FnMut(&str),
    ) -> Result<String, Error> {
        let dind_id = self.image_id(&self.dind_image, log)?;
        let pid = format!("dev.kiln.pid={}", std::process::id());
        // dockerd never runs in the host's network namespace: with `host` or
        // no network, the job gets a network of its own.
        let network = match self.network.as_deref() {
            Some(n) if n != "host" => n.to_string(),
            _ => {
                let _ = self.output(&["network", "rm", &job.name]);
                self.output(&[
                    "network",
                    "create",
                    "--label",
                    "dev.kiln.job=true",
                    "--label",
                    &pid,
                    &job.name,
                ])
                .map_err(|e| Error(format!("creating the job's network: {e}")))?;
                res.network = Some(job.name.clone());
                job.name.clone()
            }
        };
        let tmp = format!("{}-tmp", job.name);
        let _ = self.output(&["volume", "rm", "--force", &tmp]);
        self.output(&[
            "volume",
            "create",
            "--label",
            "dev.kiln.job=true",
            "--label",
            &pid,
            &tmp,
        ])
        .map_err(|e| Error(format!("creating the job's /tmp volume: {e}")))?;
        res.tmp = Some(tmp.clone());

        let sidecar = format!("{}-dind", job.name);
        log(&format!(
            "starting Docker daemon ({}, privileged)",
            self.dind_image
        ));
        let mut args: Vec<String> = vec![
            "run".into(),
            "--detach".into(),
            "--privileged".into(),
            "--name".into(),
            sidecar.clone(),
            "--label".into(),
            "dev.kiln.job=true".into(),
            "--label".into(),
            pid.clone(),
            "--network".into(),
            network,
            "--env".into(),
            "DOCKER_TLS_CERTDIR=".into(),
            "--volume".into(),
            format!("{}:{WORKSPACE}", job.workspace.display()),
            "--volume".into(),
            format!("{tmp}:/tmp"),
        ];
        if let Some(git) = &job.git_dir {
            args.extend([
                "--volume".into(),
                format!("{}:{WORKSPACE}/.git:ro", git.display()),
            ]);
        }
        args.extend([
            self.dind_image.clone(),
            "dockerd".into(),
            format!("--host={DOCKER_HOST}"),
            "--tls=false".into(),
        ]);
        self.output_owned(&args)
            .map_err(|e| Error(format!("starting the job's Docker daemon: {e}")))?;
        res.sidecar = Some(sidecar.clone());

        let deadline = Instant::now() + DAEMON_START;
        loop {
            if self
                .output(&["exec", &sidecar, "docker", "-H", DOCKER_HOST, "version"])
                .is_ok()
            {
                break;
            }
            let running = self
                .output(&["inspect", "--format", "{{.State.Running}}", &sidecar])
                .is_ok_and(|r| r == "true");
            if !running || Instant::now() >= deadline {
                let logs = self
                    .cli()
                    .args(["logs", "--tail", "5", &sidecar])
                    .stdin(Stdio::null())
                    .output()
                    .map(|o| {
                        let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                        s.push_str(&String::from_utf8_lossy(&o.stderr));
                        s.trim().replace('\n', "; ")
                    })
                    .unwrap_or_default();
                return Err(Error(format!(
                    "the job's Docker daemon didn't start: {logs}"
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(dind_id)
    }
}

/// What a job created besides its container, removed when it ends.
#[derive(Debug, Default)]
struct Resources {
    sidecar: Option<String>,
    tmp: Option<String>,
    network: Option<String>,
}

impl Resources {
    fn remove(&mut self, docker: &Docker) {
        if let Some(sidecar) = self.sidecar.take() {
            let _ = docker.output(&["rm", "--force", "--volumes", &sidecar]);
        }
        if let Some(tmp) = self.tmp.take() {
            let _ = docker.output(&["volume", "rm", "--force", &tmp]);
        }
        if let Some(network) = self.network.take() {
            let _ = docker.output(&["network", "rm", &network]);
        }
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
        if job.docker && !self.allow_dind {
            return Err(Error(
                "docker: true isn't allowed on this runner (kiln runner --allow-docker)".into(),
            ));
        }
        let mut id = self.image_id(&job.image, log)?;
        // A stale container from an interrupted run with the same name.
        let _ = self.output(&["rm", "--force", "--volumes", &job.name]);
        let _ = self.output(&["rm", "--force", "--volumes", &format!("{}-dind", job.name)]);
        let mut res = Resources::default();
        let mut daemon = None;
        if job.docker {
            match self
                .start_daemon(job, &mut res, log)
                .and_then(|dind_id| Ok((dind_id.clone(), self.cli_volume(&dind_id)?)))
            {
                Ok(d) => daemon = Some(d),
                Err(e) => {
                    res.remove(self);
                    return Err(e);
                }
            }
        }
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
        if let (Some((dind_id, cli)), Some(sidecar), Some(tmp)) = (&daemon, &res.sidecar, &res.tmp)
        {
            args.extend([
                "--network".into(),
                format!("container:{sidecar}"),
                "--volume".into(),
                format!("{tmp}:/tmp"),
                "--mount".into(),
                format!(
                    "type=volume,src={cli},dst=/usr/local/bin/docker,volume-subpath=docker,readonly"
                ),
            ]);
            // The daemon's image is part of what the steps run on.
            id = format!("{id}+{dind_id}");
        } else if let Some(network) = &self.network {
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
        if let Err(e) = self.output_owned(&args) {
            let _ = self.output(&["rm", "--force", &job.name]);
            res.remove(self);
            return Err(Error(format!(
                "starting a container from {}: {e}",
                job.image
            )));
        }
        Ok(Box::new(Container {
            docker: self.clone(),
            name: job.name.clone(),
            identity: id,
            resources: res,
            finished: false,
        }))
    }
}

struct Container {
    docker: Docker,
    name: String,
    identity: String,
    resources: Resources,
    finished: bool,
}

impl JobEnv for Container {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<i32, Error> {
        let dir = join_dir(std::path::Path::new(WORKSPACE), &step.dir)?;
        let mut cmd = self.docker.cli();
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
        self.resources.remove(&self.docker);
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
