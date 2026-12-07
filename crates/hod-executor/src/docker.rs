//! Jobs in Docker containers, through the `docker` CLI.
//!
//! A job with `docker: true` also gets a Docker daemon of its own
//! (ADR-0012): a privileged `docker:dind` sidecar container. The job
//! container joins the sidecar's network namespace, and both mount the
//! workspace at [`WORKSPACE`] and one volume at `/tmp`, so what the job starts
//! through the daemon sees the same paths and `127.0.0.1` as the job.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use secrecy::ExposeSecret;

use crate::{
    COMPONENTS, DEFAULT_PATH, Error, ErrorKind, Executor, Exit, IDENTITY, IdentityFiles, JobEnv,
    JobSpec, Leftover, Masker, OUTPUTS, OomKill, OomPlace, SECRETS, STEPS, SecretFile, ServiceExit,
    StepSpec, Stop, WORKSPACE, WRAPPER, join_dir, nothing, parse_stat, stream,
};

mod gateway;
mod oom;
mod services;

/// Where a step's shell records its process ID in the container, so a
/// timeout can stop it.
const STEP_PID: &str = "/tmp/.hod-step.pid";

/// Where each step's shell appends `<index> <pid>`: its process group, for
/// [`JobEnv::leftovers`].
const STEP_PIDS: &str = "/tmp/.hod-steps";

/// The default image of a job's Docker daemon: the same Docker version as
/// the CLI in Hod's own image. `HOD_DIND_IMAGE` replaces it
/// ([`Docker::new`], and the CLI's `--dind-image`).
pub const DIND_IMAGE: &str = "docker:29.9.2-dind";

/// Where the docker CLI looks for its plugins, in the dind image and in
/// `docker: true` job containers.
const CLI_PLUGINS: &str = "/usr/local/libexec/docker/cli-plugins";

/// Where a `docker: true` job reaches its daemon: the loopback of the network
/// namespace it shares with the sidecar, so nothing outside the job can.
pub const DOCKER_HOST: &str = "tcp://127.0.0.1:2375";

/// How long a job's Docker daemon may take to answer.
const DAEMON_START: Duration = Duration::from_secs(60);

/// The labels on everything a job creates: what it is; the process that
/// made it, its pid namespace and its cleanup scope (for
/// [`Docker::remove_orphans`]); and a token only that process has (for
/// [`Docker::remove_own_containers`]: two runners on one daemon can share a
/// pid, such as 1 in containers).
fn job_labels() -> [String; 10] {
    [
        "--label".into(),
        "sh.hod.job=true".into(),
        "--label".into(),
        pid_label(),
        "--label".into(),
        format!("sh.hod.pidns={}", pid_namespace()),
        "--label".into(),
        host_label(),
        "--label".into(),
        owner_label(),
    ]
}

fn pid_label() -> String {
    format!("sh.hod.pid={}", std::process::id())
}

/// A token of this process's alone, whatever pids other processes using the
/// daemon have.
fn owner_label() -> String {
    use std::hash::{BuildHasher, Hasher};
    static OWNER: OnceLock<String> = OnceLock::new();
    let owner = OWNER.get_or_init(|| {
        // RandomState's keys come from the OS's random source.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        h.write_u128(now.as_nanos());
        format!("{:016x}", h.finish())
    });
    format!("sh.hod.owner={owner}")
}

/// The cleanup scope set with [`set_cleanup_scope`], if any.
static SCOPE: OnceLock<String> = OnceLock::new();

/// Names whose resources [`Docker::remove_orphans`] removes: one identity
/// that only one live process tree has at a time and that outlives it, such
/// as a registered runner's ID. Without it, the scope is the hostname.
///
/// Under a scope set here, what another pid namespace made is a past life
/// of the same identity (a runner whose container restarted), so its
/// resources are orphans. Under the hostname, it may be another runner's
/// that shares the hostname (`--network host`), so it stays. Takes effect
/// only before the first job's resources are made; later calls do nothing.
pub fn set_cleanup_scope(scope: &str) {
    let _ = SCOPE.set(scope.to_owned());
}

/// The pid namespace this process's pids mean something in; empty off
/// Linux.
fn pid_namespace() -> &'static str {
    static NS: OnceLock<String> = OnceLock::new();
    NS.get_or_init(|| {
        // `pid:[4026531836]`.
        let link = std::fs::read_link("/proc/self/ns/pid").ok();
        link.as_ref()
            .and_then(|l| l.to_str()?.strip_prefix("pid:[")?.strip_suffix(']'))
            .unwrap_or_default()
            .to_owned()
    })
}

/// The cleanup scope: a runner's identity, or the host.
fn host_label() -> String {
    static HOST: OnceLock<String> = OnceLock::new();
    let host = SCOPE
        .get()
        .map(|s| format!("runner:{s}"))
        .unwrap_or_else(|| HOST.get_or_init(hostname).clone());
    format!("sh.hod.host={host}")
}

/// Whether a resource made by `pid` in pid namespace `ns` is an orphan, to
/// a process in namespace `own` (empty: not known). `scoped`: under a scope
/// from [`set_cleanup_scope`], see there.
fn orphaned(pid: &str, ns: &str, own: &str, scoped: bool) -> bool {
    if ns.is_empty() || own.is_empty() || ns == own {
        pid.parse().is_ok_and(|p| !crate::process_alive(p))
    } else {
        scoped
    }
}

fn hostname() -> String {
    #[cfg(unix)]
    {
        let name = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        if !name.is_empty() {
            return name;
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into())
}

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
            // Hod's own tests set it, to a daemon that pulls through a
            // local registry (dev/start-test-services.sh).
            dind_image: std::env::var("HOD_DIND_IMAGE")
                .ok()
                .filter(|i| !i.is_empty())
                .unwrap_or_else(|| DIND_IMAGE.into()),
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
        let own = format!("label={}", owner_label());
        self.rm_containers_matching(&own);
        for kind in ["volume", "network"] {
            if let Ok(names) = self.output(&[kind, "ls", "--quiet", "--filter", &own]) {
                for name in names.split_whitespace() {
                    let _ = self.output(&[kind, "rm", name]);
                }
            }
        }
    }

    /// Removes what the jobs of processes that are gone left behind: a job
    /// process killed before it cleaned up (SIGKILL after a cancel's grace,
    /// an OOM kill, a reboot). Containers, then networks and volumes,
    /// labelled as a job's by a process in this cleanup scope (this runner,
    /// or this host; [`set_cleanup_scope`]) that no longer exists. Docker
    /// daemons shared between hosts or runners are safe: the scope keeps
    /// their resources out. Returns how many were removed.
    pub fn remove_orphans(&self) -> usize {
        let on_host = format!("label={}", host_label());
        let (own, scoped) = (pid_namespace(), SCOPE.get().is_some());
        let mut removed = 0;
        // How to list each kind, what names one, and how to remove it.
        for (list, id, rm) in [
            (
                &["ps", "--all"][..],
                "{{.ID}}",
                &["rm", "--force", "--volumes"][..],
            ),
            (&["network", "ls"][..], "{{.ID}}", &["network", "rm"][..]),
            (
                &["volume", "ls"][..],
                "{{.Name}}",
                &["volume", "rm", "--force"][..],
            ),
        ] {
            // The namespace before the pid: it may be empty, the pid not.
            let format =
                format!("{id} {{{{.Label \"sh.hod.pidns\"}}}} {{{{.Label \"sh.hod.pid\"}}}}");
            let mut args = list.to_vec();
            args.extend(["--filter", "label=sh.hod.job=true", "--filter", &on_host]);
            args.extend(["--format", &format]);
            let Ok(out) = self.output(&args) else {
                continue;
            };
            let dead: Vec<&str> = out
                .lines()
                .filter_map(|l| {
                    let mut f = l.split(' ');
                    let (id, ns, pid) = (f.next()?, f.next()?, f.next()?);
                    orphaned(pid, ns, own, scoped).then_some(id)
                })
                .collect();
            for id in dead {
                let mut args = rm.to_vec();
                args.push(id);
                if self.output(&args).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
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
                // Once more for the volumes and networks: a container
                // whose removal was still in progress used them when they
                // were removed above (a job's dind tmp volume, KIL-256).
                self.remove_own_containers();
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Removes the containers `filter` (a `docker ps --filter`) matches,
    /// with their volumes, in one `docker rm`: nothing if none do, or if
    /// listing them fails.
    fn rm_containers_matching(&self, filter: &str) {
        let Ok(ids) = self.output(&["ps", "--all", "--quiet", "--filter", filter]) else {
            return;
        };
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if !ids.is_empty() {
            let mut args = vec!["rm", "--force", "--volumes"];
            args.extend(ids);
            let _ = self.output(&args);
        }
    }

    /// IDs of the containers this process started, or `None` if Docker
    /// didn't answer.
    fn own_containers(&self) -> Option<Vec<String>> {
        let filter = format!("label={}", owner_label());
        let ids = self
            .output(&["ps", "--all", "--quiet", "--filter", &filter])
            .ok()?;
        Some(ids.split_whitespace().map(String::from).collect())
    }

    /// For tests that need Docker: whether it answers. When it doesn't,
    /// prints a skip note, or panics if `HOD_REQUIRE_DOCKER` is set, so CI
    /// can't pass on tests that never ran.
    pub fn available_for_tests() -> bool {
        if Docker::new().available() {
            return true;
        }
        if std::env::var_os("HOD_REQUIRE_DOCKER").is_some_and(|v| !v.is_empty()) {
            panic!("HOD_REQUIRE_DOCKER is set, but Docker isn't available");
        }
        eprintln!("skipping: Docker isn't available");
        false
    }

    /// A docker CLI command, in a process group of its own: signals meant
    /// for the job (a terminal's Ctrl-C, the runner stopping it) don't reach
    /// it (except `docker pull`, see [`Docker::image_id`]). The CLI can exit 0 on SIGTERM, which would look like a step that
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

    /// Runs the CLI with `input` on its stdin, which keeps values such as
    /// secrets off its command line.
    fn with_input<S: AsRef<OsStr>>(&self, args: &[S], input: &[u8]) -> Result<(), Error> {
        use std::io::Write;
        let mut child = self
            .cli()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::io("running docker (is Docker installed?)", e))?;
        let written = child.stdin.take().map(|mut w| w.write_all(input));
        let out = child
            .wait_with_output()
            .map_err(|e| Error::io("running docker", e))?;
        if out.status.success() && !matches!(written, Some(Err(_))) {
            return Ok(());
        }
        Err(Error::infra(format!(
            "docker {}: {}",
            args[0].as_ref().to_string_lossy(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }

    fn output<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String, Error> {
        let out = self
            .cli()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error::io("running docker (is Docker installed?)", e))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(Error::infra(format!(
                "docker {}: {}",
                args[0].as_ref().to_string_lossy(),
                err.trim()
            )))
        }
    }

    /// The image's ID, pulling it first if it isn't present.
    fn image_id(&self, image: &str, log: &mut dyn FnMut(&str)) -> Result<String, Error> {
        if let Ok(id) = self.output(&["image", "inspect", "--format", "{{.Id}}", image]) {
            return Ok(id);
        }
        log(&format!("pulling {image}"));
        // Unlike other docker commands, a pull stays in the job's process
        // group: a cancel (a terminal's Ctrl-C, the runner signalling the
        // job) stops it, since no container would. However it exits, the
        // image inspect after it fails, and the cancelled job ends cancelled.
        let mut cmd = Command::new(&self.program);
        cmd.args(["pull", "--quiet", image]);
        let mut pull_log = Vec::new();
        // Pull output holds no secret: the engine masks the error anyway.
        let exit = stream(
            cmd,
            &Masker::default(),
            &mut |l| pull_log.push(l.to_string()),
            &Stop::never(),
            &nothing,
        )?;
        if exit.code != 0 {
            let message = format!("pulling {image} failed: {}", pull_log.join("; "));
            return Err(match pull_failure_kind(&pull_log) {
                ErrorKind::Config => Error::config(message),
                _ => Error::infra(message),
            });
        }
        self.output(&["image", "inspect", "--format", "{{.Id}}", image])
    }

    /// A volume holding the dind image's `docker` CLI and its CLI plugins
    /// (Compose, Buildx), made once per image and kept between jobs. Job
    /// containers mount them from it, so their images don't need Docker
    /// installed.
    ///
    /// One container fills it with each binary that isn't there yet: it
    /// copies to a temporary name and renames it into place, which is
    /// atomic. So jobs filling it at the same time (parallel jobs, a
    /// runner's other slots) can't see a half-copied binary or break each
    /// other, and a binary that a running job uses is never written to.
    /// A volume made before Hod copied plugins gets them the same way.
    fn cli_volume(&self, dind_id: &str) -> Result<String, Error> {
        let short = dind_id.trim_start_matches("sha256:");
        let volume = format!("hod-docker-cli-{}", &short[..short.len().min(12)]);
        // Creating a volume that exists is a no-op.
        self.output(&[
            "volume",
            "create",
            "--label",
            "sh.hod.cache=docker-cli",
            &volume,
        ])?;
        self.output(&[
            "run",
            "--rm",
            "--entrypoint",
            "sh",
            "--volume",
            &format!("{volume}:/out"),
            &self.dind_image,
            "-c",
            // A unique temporary name: `$$` is 1 in every container. The
            // docker CLI ignores files not named `docker-*` in its plugin
            // directory, so `docker` and the temporary names can share it.
            concat!(
                "set -e; for src in /usr/local/bin/docker ",
                "/usr/local/libexec/docker/cli-plugins/docker-*; do ",
                "[ -f \"$src\" ] || continue; n=${src##*/}; ",
                "test -x \"/out/$n\" || { t=$(mktemp \"/out/.$n.XXXXXX\") && ",
                "cp \"$src\" \"$t\" && chmod 755 \"$t\" && mv -f \"$t\" \"/out/$n\"; }; done"
            ),
        ])
        .map_err(|e| e.context(format!("copying the docker CLI out of {}", self.dind_image)))?;
        Ok(volume)
    }

    /// Removes what an interrupted job with the same name left: its
    /// containers, then its network and `/tmp` volume (see
    /// [`Docker::start_daemon`]).
    fn remove_leftovers(&self, name: &str) {
        self.remove_services_of(name);
        let [guard, internal, out] = Docker::gateway_names(name);
        let _ = self.output(&[
            "rm",
            "--force",
            "--volumes",
            name,
            &format!("{name}-dind"),
            &guard,
        ]);
        let _ = self.output(&["network", "rm", name]);
        let _ = self.output(&["network", "rm", &internal, &out]);
        let _ = self.output(&["volume", "rm", "--force", &format!("{name}-tmp")]);
    }

    /// The network of a job whose namespace others join (`docker: true`,
    /// services): the runner's, unless that is `host` or unset. A daemon
    /// or a service never runs in the host's network namespace, so the job
    /// then gets a network of its own.
    fn job_network(&self, job: &JobSpec, res: &mut Resources) -> Result<String, Error> {
        // Behind a gateway, the job's network is its internal one.
        if let Some(gw) = &res.gateway {
            return Ok(gw.internal.clone());
        }
        match self.network.as_deref() {
            Some(n) if n != "host" => Ok(n.to_string()),
            _ => {
                let mut create = vec!["network".to_string(), "create".into()];
                create.extend(job_labels());
                create.push(job.name.clone());
                self.output(&create)
                    .map_err(|e| e.context("creating the job's network"))?;
                res.network = Some(job.name.clone());
                Ok(job.name.clone())
            }
        }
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
        let network = self.job_network(job, res)?;
        let tmp = format!("{}-tmp", job.name);
        let mut create = vec!["volume".to_string(), "create".into()];
        create.extend(job_labels());
        create.push(tmp.clone());
        self.output(&create)
            .map_err(|e| e.context("creating the job's /tmp volume"))?;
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
        ];
        args.extend(job_labels());
        // The sidecar owns the job's network namespace: services' names go
        // in its /etc/hosts, which the job and the services share.
        args.extend(services::add_hosts(job));
        args.extend(["--network".into(), network]);
        // The daemon's bridges are in this namespace: unfiltered, so gateway
        // guards work for what the job starts through it (KIL-262). The
        // setting is the namespace's own, and exists only with br_netfilter.
        if gateway::bridge_nf_per_namespace() {
            args.extend([
                "--sysctl".into(),
                "net.bridge.bridge-nf-call-iptables=0".into(),
            ]);
        }
        // Its containers ask the guard too, not dockerd's fallback
        // resolvers.
        let dns: Vec<String> = res
            .gateway
            .as_ref()
            .map(|gw| vec!["--dns".into(), gw.ip.clone()])
            .unwrap_or_default();
        args.extend(dns.iter().cloned());
        args.extend([
            "--env".into(),
            "DOCKER_TLS_CERTDIR=".into(),
            "--volume".into(),
            format!("{}:{WORKSPACE}", job.workspace.display()),
            "--volume".into(),
            format!("{tmp}:/tmp"),
        ]);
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
        if let Some(gw) = &res.gateway {
            args.push(format!("--dns={}", gw.ip));
        }
        // Recorded first: a `docker run` that fails after creating the
        // container leaves it behind.
        res.sidecar = Some(sidecar.clone());
        self.output(&args)
            .map_err(|e| e.context("starting the job's Docker daemon"))?;

        let deadline = Instant::now() + DAEMON_START;
        while self
            .output(&["exec", &sidecar, "docker", "-H", DOCKER_HOST, "version"])
            .is_err()
        {
            if !self.running(&sidecar) || Instant::now() >= deadline {
                return Err(Error::infra(format!(
                    "the job's Docker daemon didn't start: {}",
                    self.last_lines(&sidecar, 5)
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
    services: services::Services,
    sidecar: Option<String>,
    tmp: Option<String>,
    network: Option<String>,
    gateway: Option<gateway::Gateway>,
}

impl Resources {
    fn remove(&mut self, docker: &Docker) {
        self.services.remove(docker);
        if let Some(sidecar) = self.sidecar.take() {
            let _ = docker.output(&["rm", "--force", "--volumes", &sidecar]);
        }
        // After the containers on its network.
        if let Some(gw) = self.gateway.take() {
            docker.remove_gateway(gw);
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

    /// Signals the step running in the job's container (its process
    /// group, as a step timeout does: TERM, then KILL if it is still there
    /// after a while), and removes the component containers it started,
    /// which ends a `runs: container` step.
    fn stop_step(&self, name: &str) {
        // The step's group, read once: by the time KILL goes, a post may
        // have started and taken the PID file.
        let script = format!("p=$(cat {STEP_PID}) && kill -TERM -$p 2>/dev/null; echo $p");
        let pid = self
            .output(&["exec", "--user", "0", name, "sh", "-c", &script])
            .ok()
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        self.rm_containers_matching(&format!("name=^{name}-c[0-9]+$"));
        if let Some(pid) = pid {
            let (docker, name) = (self.clone(), name.to_string());
            std::thread::spawn(move || {
                std::thread::sleep(crate::host::INTERRUPT_GRACE);
                let script = format!("kill -KILL -{pid} 2>/dev/null");
                let _ = docker.output(&["exec", "--user", "0", &name, "sh", "-c", &script]);
            });
        }
    }

    fn interrupt(&self, name: &str) {
        // Removing the container ends the `docker exec` of its step.
        self.remove_leftovers(name);
    }

    fn start(&self, job: &JobSpec, log: &mut dyn FnMut(&str)) -> Result<Box<dyn JobEnv>, Error> {
        if job.image.is_empty() {
            return Err(Error::config("the docker executor needs an image"));
        }
        if job.docker && !self.allow_dind {
            return Err(Error::infra(
                "docker: true isn't allowed on this runner (hod runner start --allow-docker)",
            ));
        }
        let id = self.image_id(&job.image, log)?;
        let service_ids = self.pull_services(job, log)?;
        let mut images = Vec::new();
        for image in &job.images {
            images.push((image.clone(), self.image_id(image, log)?));
        }
        self.remove_leftovers(&job.name);
        let mut res = Resources::default();
        match self.start_in(job, &mut res, id, &service_ids, images, log) {
            Ok(container) => Ok(Box::new(container)),
            Err(e) => {
                self.remove_job(&job.name, &mut res);
                Err(e)
            }
        }
    }
}

impl Docker {
    /// Starts `job`'s container and what it needs: its guard, Docker
    /// daemon, network and services, each recorded in `res` as it is
    /// made, so that [`Docker::remove_job`] removes them if a later one
    /// fails.
    fn start_in(
        &self,
        job: &JobSpec,
        res: &mut Resources,
        mut id: String,
        service_ids: &[String],
        images: Vec<(String, String)>,
        log: &mut dyn FnMut(&str),
    ) -> Result<Container, Error> {
        if let Some(g) = &job.guard {
            self.start_gateway(job, g, &mut res.gateway, log)?;
        }
        let daemon = if job.docker {
            let dind_id = self.start_daemon(job, res, log)?;
            let cli = self.cli_volume(&dind_id)?;
            Some((dind_id, cli))
        } else {
            None
        };
        let workspace = format!("{}:{WORKSPACE}", job.workspace.display());
        let mut args: Vec<String> = vec![
            "run".into(),
            "--detach".into(),
            "--name".into(),
            job.name.clone(),
        ];
        args.extend(job_labels());
        // What a component's own container gets too.
        let mut mounts: Vec<String> = vec!["--volume".into(), workspace];
        if let Some(git) = &job.git_dir {
            mounts.extend([
                "--volume".into(),
                format!("{}:{WORKSPACE}/.git:ro", git.display()),
            ]);
        }
        if let Some(outputs) = &job.outputs {
            mounts.extend([
                "--volume".into(),
                format!("{}:{OUTPUTS}", outputs.display()),
            ]);
        }
        // Copies taken when the job started, read-only: a step can't change
        // the component a later step runs.
        for (dir, name) in &job.components {
            mounts.extend([
                "--volume".into(),
                format!("{}:{COMPONENTS}/{name}:ro", dir.display()),
            ]);
        }
        if let Some(steps) = &job.steps_dir {
            mounts.extend(["--volume".into(), format!("{}:{STEPS}", steps.display())]);
        }
        // In memory only, never in the container's layer or a volume. Root
        // owns both directories and writes the files in them, owned by the
        // step's user, mode 0400: a step can read and list them but can't
        // put anything there, such as a symlink for root's next write to
        // follow.
        if job.secrets.is_some() {
            mounts.extend([
                "--tmpfs".into(),
                format!("{SECRETS}:rw,noexec,nosuid,nodev,size=1m,mode=0755"),
            ]);
        }
        if job.identity.is_some() {
            mounts.extend([
                "--tmpfs".into(),
                format!("{IDENTITY}:rw,noexec,nosuid,nodev,size=1m,mode=0755"),
            ]);
        }
        args.extend(mounts.iter().cloned());
        args.extend([
            "--workdir".into(),
            WORKSPACE.into(),
            "--entrypoint".into(),
            "sh".into(),
        ]);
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
                // Where the docker CLI looks for plugins: `docker compose`
                // and `docker buildx`.
                "--mount".into(),
                format!("type=volume,src={cli},dst={CLI_PLUGINS},readonly"),
            ]);
            // The daemon's image is part of what the steps run on.
            id = format!("{id}+{dind_id}");
        } else if !job.services.is_empty() {
            // The job container owns the namespace the services join.
            args.extend(["--network".into(), self.job_network(job, res)?]);
            args.extend(services::add_hosts(job));
        } else if let Some(gw) = &res.gateway {
            args.extend(["--network".into(), gw.internal.clone()]);
        } else if let Some(network) = &self.network {
            args.extend(["--network".into(), network.clone()]);
        }
        // The owner of the job's namespace resolves through the guard; a
        // container that joins the namespace shares its resolv.conf.
        if let (Some(gw), None) = (&res.gateway, &res.sidecar) {
            args.extend(["--dns".into(), gw.ip.clone()]);
        }
        // Keep the container alive until it is removed; exit at once on TERM.
        args.extend([
            job.image.clone(),
            "-c".into(),
            "trap 'exit 0' TERM; while :; do sleep 3600 & wait; done".into(),
        ]);
        self.output(&args)
            .map_err(|e| e.context(format!("starting a container from {}", job.image)))?;
        let owner = res.sidecar.clone().unwrap_or_else(|| job.name.clone());
        let routed = match &res.gateway {
            Some(gw) => self.route_through(&owner, gw),
            None => Ok(()),
        };
        routed
            .and_then(|()| self.start_services(job, &owner, &mut res.services, log))
            .and_then(|()| self.wait_ready(job, &job.name, log))?;
        Ok(Container {
            docker: self.clone(),
            name: job.name.clone(),
            identity: id,
            services_identity: Docker::services_identity(job, service_ids),
            resources: std::mem::take(res),
            secrets: job.secrets.is_some(),
            identity_dir: job.identity.is_some(),
            masker: job.masker.clone(),
            user: None,
            path: None,
            owner,
            mounts,
            images,
            oom: oom::Watch::default(),
            oom_found: Vec::new(),
            finished: false,
        })
    }

    /// Removes a job's services, then its container, then what else it
    /// made (`res`): what a failed start made, and a finished job.
    fn remove_job(&self, name: &str, res: &mut Resources) {
        // Services first: they lose their network with the job container.
        res.services.remove(self);
        let _ = self.output(&["rm", "--force", "--volumes", name]);
        res.remove(self);
    }
}

struct Container {
    docker: Docker,
    name: String,
    identity: String,
    services_identity: String,
    resources: Resources,
    /// It has a tmpfs at [`SECRETS`].
    secrets: bool,
    /// It has a tmpfs at [`IDENTITY`].
    identity_dir: bool,
    /// Masks the job's secrets in its steps' output ([`JobSpec::masker`]).
    masker: Masker,
    /// `uid:gid` of the user steps run as, once looked up.
    user: Option<String>,
    /// The container's PATH, once looked up.
    path: Option<String>,
    /// The container whose network the job's other containers join.
    owner: String,
    /// The mounts a component's own container gets too.
    mounts: Vec<String>,
    /// The components' images and their IDs.
    images: Vec<(String, String)>,
    /// The OOM counters of the job's containers, as last reported.
    oom: oom::Watch,
    /// OOM kills found in containers that are gone (a component's), for
    /// the next [`JobEnv::oom_kills`].
    oom_found: Vec<OomKill>,
    finished: bool,
}

impl Container {
    /// `uid:gid` of the user steps run as: the image's.
    fn user(&mut self) -> Result<String, Error> {
        if let Some(u) = &self.user {
            return Ok(u.clone());
        }
        let u = self
            .docker
            .output(&["exec", &self.name, "sh", "-c", "echo $(id -u):$(id -g)"])?;
        self.user = Some(u.clone());
        Ok(u)
    }

    /// Writes the step's secrets to [`SECRETS`], values through stdin, and
    /// returns their paths. On an error, what was written is removed.
    fn put_secrets(&mut self, secrets: &[SecretFile]) -> Result<Vec<String>, Error> {
        if secrets.is_empty() {
            return Ok(Vec::new());
        }
        if !self.secrets {
            return Err(Error::infra("the job has no secrets directory"));
        }
        let user = self.user()?;
        let mut paths = Vec::new();
        for s in secrets {
            let path = format!("{SECRETS}/{}", s.name);
            paths.push(path.clone());
            let script = "umask 077; rm -f \"$1\" && cat >\"$1\" && chown -h \"$2\" \"$1\" && chmod 0400 \"$1\"";
            let args = [
                "exec",
                "-i",
                "--user",
                "0",
                &self.name,
                "sh",
                "-c",
                script,
                "hod-secret",
                &path,
                &user,
            ];
            if let Err(e) = self
                .docker
                .with_input(&args, s.value.expose_secret().as_bytes())
            {
                self.remove_secrets(&paths);
                return Err(e.context(format!("writing secret {}", s.name)));
            }
        }
        Ok(paths)
    }

    fn remove_secrets(&self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let mut args = vec!["exec", "--user", "0", &self.name, "rm", "-f", "--"];
        args.extend(paths.iter().map(String::as_str));
        let _ = self.docker.output(&args);
    }
}

/// Writes OIDC tokens into a container's [`IDENTITY`] tmpfs with `docker
/// exec`, which works while a step runs.
struct ContainerIdentity {
    docker: Docker,
    name: String,
    user: String,
}

impl IdentityFiles for ContainerIdentity {
    fn dir(&self) -> String {
        IDENTITY.to_string()
    }

    fn write(&self, name: &str, token: &str) -> Result<(), Error> {
        // Written beside it, then renamed over it: a reader never sees half
        // a token.
        let script = "umask 077; t=\"$1.new\"; rm -f \"$t\" && cat >\"$t\" && chown -h \"$2\" \"$t\" && chmod 0400 \"$t\" && mv -f \"$t\" \"$1\"";
        let path = format!("{IDENTITY}/{name}");
        let args = [
            "exec",
            "-i",
            "--user",
            "0",
            &self.name,
            "sh",
            "-c",
            script,
            "hod-identity",
            &path,
            &self.user,
        ];
        self.docker
            .with_input(&args, token.as_bytes())
            .map_err(|e| e.context(format!("writing OIDC token {name}")))
    }

    fn remove(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let paths: Vec<String> = names.iter().map(|n| format!("{IDENTITY}/{n}")).collect();
        let mut args = vec!["exec", "--user", "0", &self.name, "rm", "-f", "--"];
        args.extend(paths.iter().map(String::as_str));
        let _ = self.docker.output(&args);
    }
}

/// Shell that sets each of `secrets`' variables from its file, trailing
/// newlines and all, before the step's script runs. Only names are in it,
/// and names are variable names.
fn secret_env_prelude(secrets: &[SecretFile]) -> String {
    let mut out = String::new();
    for s in secrets.iter().filter(|s| !s.env.is_empty()) {
        let (env, name) = (&s.env, &s.name);
        out.push_str(&format!(
            "{env}=\"$(cat {SECRETS}/{name}; printf x)\"; {env}=\"${{{env}%x}}\"; export {env}; "
        ));
    }
    out
}

impl JobEnv for Container {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn identity_files(&mut self) -> Result<Arc<dyn IdentityFiles>, Error> {
        if !self.identity_dir {
            return Err(Error::infra("the job has no OIDC token directory"));
        }
        Ok(Arc::new(ContainerIdentity {
            docker: self.docker.clone(),
            name: self.name.clone(),
            user: self.user()?,
        }))
    }

    fn services_identity(&self) -> &str {
        &self.services_identity
    }

    fn service_exits(&mut self) -> Vec<ServiceExit> {
        self.docker.service_exits(&mut self.resources.services)
    }

    fn oom_kills(&mut self) -> Vec<OomKill> {
        let mut found = std::mem::take(&mut self.oom_found);
        let docker = &self.docker;
        found.extend(self.oom.check(docker, &self.name, OomPlace::Job));
        for (svc, container) in &self.resources.services.containers {
            found.extend(
                self.oom
                    .check(docker, container, OomPlace::Service(svc.clone())),
            );
        }
        if let Some(sidecar) = &self.resources.sidecar {
            found.extend(self.oom.check(docker, sidecar, OomPlace::Docker));
        }
        found
    }

    fn guard_exited(&mut self) -> Option<String> {
        let gw = self.resources.gateway.as_mut()?;
        self.docker.gateway_exited(gw)
    }

    fn leftovers(&mut self) -> Vec<Leftover> {
        // Our own shell's ID, the steps' process groups, then every
        // process. PID 1's group is the container's own loop.
        let script = format!(
            "echo $$; cat {STEP_PIDS} 2>/dev/null; echo --; cat /proc/[0-9]*/stat 2>/dev/null"
        );
        let Ok(out) = self
            .docker
            .output(&["exec", "--user", "0", &self.name, "sh", "-c", &script])
        else {
            return Vec::new();
        };
        let mut lines = out.lines();
        let own: Option<u32> = lines.next().and_then(|l| l.trim().parse().ok());
        let mut steps = std::collections::HashMap::new();
        for line in lines.by_ref().take_while(|l| *l != "--") {
            if let Some((index, pid)) = line.split_once(' ')
                && let (Ok(index), Ok(pid)) = (index.parse::<usize>(), pid.trim().parse::<u32>())
            {
                steps.insert(pid, index);
            }
        }
        lines
            .filter_map(parse_stat)
            .filter(|p| p.pgrp != 1 && p.pid != 1 && Some(p.pgrp) != own)
            .map(|p| Leftover {
                pid: p.pid,
                step: steps.get(&p.pgrp).copied(),
                command: p.comm,
            })
            .collect()
    }

    fn run(&mut self, step: &StepSpec, log: &mut dyn FnMut(&str)) -> Result<Exit, Error> {
        let dir = join_dir(std::path::Path::new(WORKSPACE), &step.dir)?;
        let mut cmd = self.docker.cli();
        cmd.arg("exec").arg("--workdir").arg(&dir);
        for (k, v) in &step.env {
            cmd.arg("--env").arg(format!("{k}={v}"));
        }
        // `--env NAME` takes the value from the docker CLI's environment,
        // so it isn't on the command line.
        for (k, v) in &step.secret_env {
            cmd.arg("--env").arg(k).env(k, v);
        }
        // A `docker exec` process leads a session of its own in the
        // container: the step's shell records its ID, so a timeout can stop
        // its whole process group there. Signalling the docker CLI wouldn't
        // reach it.
        let secrets = self.put_secrets(&step.secrets)?;
        let wrapper = format!(
            "echo $$ 2>/dev/null >{STEP_PID}; echo \"{} $$\" 2>/dev/null >>{STEP_PIDS}; {}{WRAPPER}",
            step.index,
            secret_env_prelude(&step.secrets)
        );
        cmd.args([&self.name, "sh", "-c", &wrapper, "hod-step", &step.script]);
        let (docker, name) = (self.docker.clone(), self.name.clone());
        let signal = move |_pid: u32, kill: bool| {
            let sig = if kill { "KILL" } else { "TERM" };
            // No `--`: busybox kill rejects it, and takes a negative ID as is.
            let script = format!("kill -{sig} -$(cat {STEP_PID}) 2>/dev/null");
            let _ = docker.output(&["exec", "--user", "0", &name, "sh", "-c", &script]);
        };
        let stop = Stop {
            timeout: step.timeout,
            grace: step.grace,
            signal: &signal,
        };
        let exit = stream(cmd, &self.masker, log, &stop, &nothing);
        self.remove_secrets(&secrets);
        exit
    }

    fn run_component(
        &mut self,
        image: &str,
        root: bool,
        files: &[(&str, &secrecy::SecretString)],
        step: &StepSpec,
        log: &mut dyn FnMut(&str),
    ) -> Result<Exit, Error> {
        // Kills an earlier component step left unasked for (its outcome
        // wasn't a failure: it was stopped) aren't this step's.
        self.oom_found.clear();
        let user = if root {
            "0:0".to_string()
        } else {
            self.user()?
        };
        let name = format!("{}-c{}", self.name, step.index);
        let _ = self.docker.output(&["rm", "--force", "--volumes", &name]);
        let mut args: Vec<String> = vec![
            "run".into(),
            "--detach".into(),
            "--name".into(),
            name.clone(),
        ];
        args.extend(job_labels());
        // Labelled as the job's, so removing the job's leftovers, or
        // interrupting it, removes this one too.
        args.extend([
            "--label".into(),
            format!("{}={}", services::JOB_NAME_LABEL, self.name),
            "--network".into(),
            format!("container:{}", self.owner),
        ]);
        args.extend(self.mounts.iter().cloned());
        args.extend([
            "--workdir".into(),
            WORKSPACE.into(),
            "--user".into(),
            user.clone(),
            "--entrypoint".into(),
            "sh".into(),
            image.to_string(),
            "-c".into(),
            "trap 'exit 0' TERM; while :; do sleep 3600 & wait; done".into(),
        ]);
        self.docker
            .output(&args)
            .map_err(|e| e.context(format!("starting the component's container from {image}")))?;
        // The same steps as the job container's: secrets and identity
        // written by exec, the entrypoint run through the wrapper.
        let mut c = Container {
            docker: self.docker.clone(),
            name: name.clone(),
            identity: String::new(),
            services_identity: String::new(),
            resources: Resources::default(),
            secrets: self.secrets,
            identity_dir: self.identity_dir,
            masker: self.masker.clone(),
            user: Some(user),
            path: None,
            owner: self.owner.clone(),
            mounts: Vec::new(),
            images: Vec::new(),
            oom: oom::Watch::default(),
            oom_found: Vec::new(),
            // Removed below, without handing the workspace back yet.
            finished: true,
        };
        // Exported files, as the container's user (its default for exec),
        // go with the container: nothing to put back.
        let exit = files
            .iter()
            .try_for_each(|(path, contents)| {
                c.place_file(path, contents)
                    .map_err(|e| e.context(format!("placing {path}")))
            })
            .and_then(|()| c.run(step, log));
        // Its counters go with it.
        if matches!(exit, Ok(e) if e.code != 0 && !e.timed_out)
            && let Some(kill) =
                self.oom
                    .check(&self.docker, &name, OomPlace::Component(image.to_string()))
        {
            self.oom_found.push(kill);
        }
        let _ = self.docker.output(&["rm", "--force", "--volumes", &name]);
        exit
    }

    fn export_files_dir(&mut self) -> Result<String, Error> {
        if !self.secrets {
            return Err(Error::infra("the job has no secrets directory"));
        }
        let user = self.user()?;
        let dir = format!("{SECRETS}/.exports");
        self.docker.output(&[
            "exec",
            "--user",
            "0",
            &self.name,
            "sh",
            "-c",
            r#"rm -rf "$1" && mkdir -m 700 "$1" && chown "$2" "$1""#,
            "hod-exports",
            &dir,
            &user,
        ])?;
        Ok(dir)
    }

    fn take_export_file(&mut self, name: &str) -> Result<Option<secrecy::SecretString>, Error> {
        let path = format!("{SECRETS}/.exports/{name}");
        // As the step user, who owns .exports: a link there must not make
        // root read a file the step couldn't (audit 2026-12-02, finding 5).
        let user = self.user()?;
        let out = self
            .docker
            .cli()
            .args(["exec", "--user", &user, &self.name, "sh", "-c"])
            .args([
                r#"[ -L "$1" ] && exit 4; [ -f "$1" ] || exit 3; [ -r "$1" ] || exit 5; cat "$1""#,
                "hod-export",
                &path,
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error::io("running docker", e))?;
        match out.status.code() {
            Some(0) => String::from_utf8(out.stdout)
                .map(|s| Some(secrecy::SecretString::from(s)))
                .map_err(|_| Error::config(format!("{name} isn't UTF-8"))),
            Some(3) => Ok(None),
            Some(4) => Err(Error::config(format!(
                "{name} is a link; write the file's content to $HOD_EXPORT_FILES/{name}"
            ))),
            Some(5) => Err(Error::config(format!(
                "{name} isn't readable by the step's user; leave $HOD_EXPORT_FILES/{name} readable"
            ))),
            _ => Err(Error::infra(format!(
                "reading {name}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    fn clear_export_files(&mut self) {
        let dir = format!("{SECRETS}/.exports");
        let _ = self
            .docker
            .output(&["exec", "--user", "0", &self.name, "rm", "-rf", "--", &dir]);
    }

    fn place_file(&mut self, path: &str, contents: &secrecy::SecretString) -> Result<(), Error> {
        self.docker.with_input(
            &[
                "exec",
                "-i",
                &self.name,
                "sh",
                "-c",
                crate::PLACE_FILE,
                "hod-place",
                path,
            ],
            contents.expose_secret().as_bytes(),
        )
    }

    fn unplace_file(&mut self, path: &str) {
        let _ = self.docker.output(&[
            "exec",
            &self.name,
            "sh",
            "-c",
            crate::UNPLACE_FILE,
            "hod-unplace",
            path,
        ]);
    }

    fn image_identity(&self, image: &str) -> Option<&str> {
        self.images
            .iter()
            .find(|(i, _)| i == image)
            .map(|(_, id)| id.as_str())
    }

    fn base_path(&mut self) -> Result<String, Error> {
        if let Some(p) = &self.path {
            return Ok(p.clone());
        }
        let p = self
            .docker
            .output(&["exec", &self.name, "sh", "-c", "printf %s \"$PATH\""])?;
        // An image that sets no PATH (actions/runner#3210 lost `sh` there).
        let p = if p.is_empty() {
            DEFAULT_PATH.to_string()
        } else {
            p
        };
        self.path = Some(p.clone());
        Ok(p)
    }

    fn can_copy(&self) -> bool {
        true
    }

    fn copy_in(&mut self, from: &Path, to: &str) -> Result<(), Error> {
        self.docker
            .output(&["exec", "--user", "0", &self.name, "mkdir", "-p", to])?;
        // `src/.` copies a directory's contents into `to`; a file replaces it.
        let src = if from.is_dir() {
            format!("{}/.", from.display())
        } else {
            from.display().to_string()
        };
        self.docker
            .output(&["cp", "--quiet", &src, &format!("{}:{to}", self.name)])?;
        // docker cp leaves files to root; steps may run as the image's user.
        let user = self.user()?;
        if !user.is_empty() && user != "0:0" {
            self.docker
                .output(&["exec", "--user", "0", &self.name, "chown", "-R", &user, to])?;
        }
        Ok(())
    }

    fn copy_out(&mut self, from: &str, to: &Path) -> Result<bool, Error> {
        if self
            .docker
            .output(&["exec", &self.name, "test", "-e", from])
            .is_err()
        {
            return Ok(false);
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::io(parent.display().to_string(), e))?;
        }
        // Some caches are read-only (Go's module cache): docker cp couldn't
        // fill the directories it creates here, nor could they be removed.
        self.docker.output(&[
            "exec", "--user", "0", &self.name, "chmod", "-R", "u+w", from,
        ])?;
        self.docker.output(&[
            "cp",
            "--quiet",
            &format!("{}:{from}", self.name),
            &to.display().to_string(),
        ])?;
        Ok(true)
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        // With rootful Docker, files the steps wrote belong to root; hand them
        // back so the engine can delete the workspace, the outputs
        // directory and the component steps' directories. Harmless when
        // rootless, and when there are no outputs.
        #[cfg(unix)]
        {
            let uid = rustix::process::getuid().as_raw();
            let gid = rustix::process::getgid().as_raw();
            let _ = self.docker.output(&[
                "exec",
                "--user",
                "0",
                &self.name,
                "sh",
                "-c",
                &format!("chown -R {uid}:{gid} {WORKSPACE}; [ ! -d {OUTPUTS} ] || chown -R {uid}:{gid} {OUTPUTS}; [ ! -d {STEPS} ] || chown -R {uid}:{gid} {STEPS}"),
            ]);
        }
        self.docker.remove_job(&self.name, &mut self.resources);
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Whose fault a failed `docker pull` is, from what it printed. A tag the
/// registry doesn't have, or a reference that isn't one, fails the same way
/// on every runner: [`ErrorKind::Config`]. Anything else, or anything
/// unrecognised, may pass on another try: [`ErrorKind::Infra`]. That
/// includes a pull the registry refuses: logins and credential helpers are
/// each runner's own, and Docker Hub says "pull access denied" both for a
/// repository that doesn't exist and for a private one without a login.
fn pull_failure_kind(output: &[String]) -> ErrorKind {
    // Checked first: a daemon or registry that is down or busy says so,
    // whatever else the message holds.
    const PASSING: &[&str] = &[
        "toomanyrequests",
        "rate limit",
        "cannot connect to the docker daemon",
        "connection refused",
        "connection reset",
        "timeout",
        "tls handshake",
        "no such host",
        "service unavailable",
        "internal server error",
        // This runner's credential helper is missing or broken.
        "error getting credentials",
        "executable file not found",
        // This runner's login: missing, expired or not allowed.
        "unauthorized",
        "pull access denied",
        "may require 'docker login'",
        "denied",
        "bad gateway",
    ];
    // A registry's "not found" page can be a mirror's: only the manifest
    // the registry itself says it lacks counts.
    const LASTING: &[&str] = &["manifest unknown", "invalid reference format"];
    let text = output.join("\n").to_lowercase();
    if PASSING.iter().any(|m| text.contains(m)) {
        ErrorKind::Infra
    } else if LASTING.iter().any(|m| text.contains(m)) {
        ErrorKind::Config
    } else {
        ErrorKind::Infra
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_failures_are_classified() {
        let kind = |line: &str| pull_failure_kind(&[line.to_string()]);
        // What Docker 27 prints.
        for lasting in [
            "Error response from daemon: manifest for alpine:nope not found: manifest unknown: manifest unknown",
            "invalid reference format: repository name (library/Alpine) must be lowercase",
        ] {
            assert_eq!(kind(lasting), ErrorKind::Config, "{lasting}");
        }
        for passing in [
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            "Error response from daemon: toomanyrequests: You have reached your pull rate limit.",
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": net/http: request canceled while waiting for connection (Client.Timeout exceeded while awaiting headers)",
            "Error response from daemon: Get \"https://hod.invalid/v2/\": dial tcp: lookup hod.invalid: no such host",
            "Error response from daemon: received unexpected HTTP status: 503 Service Unavailable",
            "error getting credentials - err: exec: \"docker-credential-ecr-login\": executable file not found in $PATH, out: ``",
            // A login is each runner's own: another may have one.
            "Error response from daemon: pull access denied for nosuchimage, repository does not exist or may require 'docker login': denied: requested access to the resource is denied",
            "Error response from daemon: Head \"https://ghcr.io/v2/acme/private/manifests/1\": unauthorized",
            "Error response from daemon: manifest for ghcr.io/acme/private:1 not found: manifest unknown: denied",
            // A mirror's 404, not the registry's.
            "Error response from daemon: Get \"https://mirror.internal/v2/library/alpine/manifests/3\": 404 not found",
            "something new",
        ] {
            assert_eq!(kind(passing), ErrorKind::Infra, "{passing}");
        }
    }

    fn docker(args: &[&str]) -> String {
        let out = Command::new("docker").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn orphans_of_dead_processes_are_removed() {
        if !Docker::available_for_tests() {
            return;
        }
        let mut child = Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let name = |what: &str| format!("hod-orphan-test-{}-{what}", std::process::id());
        let (orphan, alive, elsewhere) = (name("dead"), name("alive"), name("elsewhere"));
        // Same hostname, another pid namespace: its pids aren't ours to judge.
        let other_ns = name("other-ns");
        let create = |vol: &str, pid: u32, ns: &str, host: &str| {
            docker(&[
                "volume",
                "create",
                "--label",
                "sh.hod.job=true",
                "--label",
                &format!("sh.hod.pid={pid}"),
                "--label",
                &format!("sh.hod.pidns={ns}"),
                "--label",
                host,
                vol,
            ]);
        };
        let own = pid_namespace();
        create(&orphan, dead, own, &host_label());
        create(&alive, std::process::id(), own, &host_label());
        create(&elsewhere, dead, own, "sh.hod.host=another-host");
        create(&other_ns, dead, "1", &host_label());

        Docker::new().remove_orphans();
        let left = docker(&[
            "volume",
            "ls",
            "--quiet",
            "--filter",
            "name=hod-orphan-test-",
        ]);
        let left: Vec<&str> = left.lines().collect();
        assert!(!left.contains(&orphan.as_str()), "{left:?}");
        assert!(left.contains(&alive.as_str()), "{left:?}");
        assert!(left.contains(&elsewhere.as_str()), "{left:?}");
        assert!(left.contains(&other_ns.as_str()), "{left:?}");
        docker(&["volume", "rm", &alive, &elsewhere, &other_ns]);
    }

    #[test]
    fn another_namespace_is_a_past_life_only_under_a_runner_scope() {
        let own = "4026531836";
        // Same namespace, or one not known: the pid decides.
        assert!(!orphaned(&std::process::id().to_string(), own, own, true));
        assert!(!orphaned(&std::process::id().to_string(), "", own, false));
        // Another namespace: a restarted runner's, or another runner's.
        assert!(orphaned(&std::process::id().to_string(), "9", own, true));
        assert!(!orphaned("1", "9", own, false));
    }

    #[test]
    fn another_process_with_our_pid_keeps_its_resources() {
        if !Docker::available_for_tests() {
            return;
        }
        let vol = format!("hod-owner-test-{}", std::process::id());
        docker(&[
            "volume",
            "create",
            "--label",
            "sh.hod.job=true",
            "--label",
            &pid_label(),
            "--label",
            "sh.hod.owner=someone-else",
            &vol,
        ]);
        // What remove_own_containers would remove, without removing it:
        // under `cargo test` other tests in this process own resources too.
        let own = docker(&[
            "volume",
            "ls",
            "--quiet",
            "--filter",
            &format!("label={}", owner_label()),
        ]);
        docker(&["volume", "rm", &vol]);
        assert!(!own.split_whitespace().any(|v| v == vol), "{own:?}");
    }

    #[test]
    fn jobs_filling_the_cli_volume_at_once_all_get_it() {
        if !Docker::available_for_tests() {
            return;
        }
        let d = Docker::new();
        d.image_id(&d.dind_image, &mut |_| {}).unwrap();
        // An ID of our own, so the volume is new and no other test uses it.
        let id = format!("sha256:t{:011x}", std::process::id());
        let volumes: Vec<String> = std::thread::scope(|s| {
            let fills: Vec<_> = (0..4).map(|_| s.spawn(|| d.cli_volume(&id))).collect();
            fills
                .into_iter()
                .map(|f| f.join().unwrap().unwrap())
                .collect()
        });
        assert!(volumes.windows(2).all(|w| w[0] == w[1]), "{volumes:?}");
        let version = d.output(&[
            "run",
            "--rm",
            "--entrypoint",
            "/cli/docker",
            "--volume",
            &format!("{}:/cli:ro", volumes[0]),
            &d.dind_image,
            "--version",
        ]);
        docker(&["volume", "rm", &volumes[0]]);
        assert!(version.unwrap().starts_with("Docker version"));
    }

    /// A `docker` that logs each command, fails every one whose
    /// arguments contain `fail_on`, and answers the rest as a daemon
    /// would enough for `start`.
    #[cfg(unix)]
    fn fake_docker(dir: &Path, fail_on: &str) -> Docker {
        let script = dir.join("docker");
        let log = dir.join("log");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in *'{fail_on}'*) [ -n '{fail_on}' ] && exit 1 ;; esac
case "$*" in
  "image inspect"*) echo sha256:image ;;
  *"{{{{.State.Running}}}}"*) echo true ;;
  "network create"*) echo net-id ;;
  "run --detach"*) echo container-id ;;
  *"{{{{.Id}}}} {{{{.State.OOMKilled}}}}"*) echo "$4-id false 0" ;;
  *"hod-t-job-c1 sh -c p="*) echo oom 0; echo oom_kill 2 ;;
esac
exit 0
"#,
                log = log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Docker {
            program: script.display().to_string(),
            ..Docker::default()
        }
    }

    /// Whatever a failed start made, it removes: each container it ran
    /// and each network it created (fake daemon, so the commands only).
    #[cfg(unix)]
    #[test]
    fn a_failed_start_removes_what_it_made() {
        let base = std::env::temp_dir().join(format!("hod-fake-docker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let job = |services: bool| JobSpec {
            name: "hod-t-job".into(),
            image: "alpine".into(),
            workspace: base.join("ws"),
            services: if services {
                vec![crate::ServiceSpec {
                    name: "db".into(),
                    image: "postgres".into(),
                    ..Default::default()
                }]
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        let cases = [
            ("docker-run", false, "run --detach --name hod-t-job "),
            ("job-network", true, "network create"),
            ("service-run", true, "run --detach --name hod-t-job-svc-db"),
            ("started", true, "never matches"),
        ];
        for (case, services, fail_on) in cases {
            let dir = base.join(case);
            std::fs::create_dir_all(&dir).unwrap();
            let d = fake_docker(&dir, fail_on);
            match d.start(&job(services), &mut |_| {}) {
                Ok(mut env) => {
                    assert_eq!(case, "started");
                    env.finish();
                }
                Err(_) => assert_ne!(case, "started"),
            }
            let log = std::fs::read_to_string(dir.join("log")).unwrap();
            if let Some(out) = std::env::var_os("HOD_FAKE_DOCKER_LOGS") {
                let out = Path::new(&out);
                std::fs::create_dir_all(out).unwrap();
                std::fs::write(out.join(case), &log).unwrap();
            }
            let lines: Vec<&str> = log.lines().collect();
            for (i, l) in lines.iter().enumerate() {
                let made = match l.split_whitespace().collect::<Vec<_>>().as_slice() {
                    ["run", "--detach", "--name", name, ..] => Some(("rm", *name)),
                    ["network", "create", .., name] => Some(("network rm", *name)),
                    _ => None,
                };
                // The command that failed made nothing.
                if let Some((rm, name)) = made
                    && !l.contains(fail_on)
                {
                    assert!(
                        lines[i + 1..]
                            .iter()
                            .any(|r| r.starts_with(rm) && r.split_whitespace().any(|w| w == name)),
                        "{case}: {name} isn't removed:\n{log}"
                    );
                }
            }
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A component's container is removed after its step: what the OOM
    /// killer killed in it is read before that, and reported with the
    /// job's (fake daemon: its counters say 2 kills, no limit reached).
    #[cfg(unix)]
    #[test]
    fn a_failed_component_steps_oom_kills_are_read_before_its_container_goes() {
        let dir = std::env::temp_dir().join(format!("hod-fake-oom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = fake_docker(&dir, "hod-step");
        let job = JobSpec {
            name: "hod-t-job".into(),
            image: "alpine".into(),
            workspace: dir.join("ws"),
            ..Default::default()
        };
        let mut env = d.start(&job, &mut |_| {}).unwrap();
        let step = StepSpec {
            index: 1,
            script: "build".into(),
            ..Default::default()
        };
        let exit = env
            .run_component("builder:1", false, &[], &step, &mut |_| {})
            .unwrap();
        assert_ne!(exit.code, 0);
        let kills = env.oom_kills();
        env.finish();
        assert_eq!(
            kills,
            vec![OomKill {
                place: OomPlace::Component("builder:1".into()),
                processes: 2,
                at_least: false,
                limit: false,
            }]
        );
        let log = std::fs::read_to_string(dir.join("log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        let probe = lines
            .iter()
            .position(|l| l.starts_with("exec --user 0 hod-t-job-c1 sh -c p="))
            .expect("its counters are read");
        let removed = lines
            .iter()
            .rposition(|l| *l == "rm --force --volumes hod-t-job-c1")
            .expect("it is removed");
        assert!(probe < removed, "{log}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
