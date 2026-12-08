//! `hod-runner start`: the supervisor (runner-protocol.md, sections 2, 3, 5, 10).
//! It registers with the server once, keeping its identity in its state
//! directory (identity.rs), then syncs in a loop: each `Sync` reports the
//! jobs it runs, renewing their leases, and brings back jobs to start and
//! jobs to cancel. Each job runs in its own task (assignment.rs) and process.
//!
//! **Access tokens.** The runner gets a 1 h access token with an assertion
//! signed by its key, at start and again at two thirds of the token's life.
//! It registers again only when the server refuses its key.
//!
//! **Fencing.** A job's lease runs out `lease_ttl` after the last `Sync` that
//! listed it was *sent*. The runner stops the job earlier, leaving time for
//! the stop itself (the cancel grace, then SIGKILL; [`lease_deadline`]).
//! When that deadline passes without a successful `Sync`, the runner stops
//! the job and never completes it, so it is gone before the server can hand
//! it to another runner, and two copies never run at once.
//!
//! **Stopping.** The first Ctrl-C (or SIGTERM) stops taking jobs and waits
//! for running ones to finish; the second stops them without completing
//! them, and the server requeues them when their leases expire.

use anyhow::Context as _;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use clap::Args;
use connectrpc::ErrorCode;
use connectrpc::client::{CallOptions, ClientConfig, HttpClient};
use hod_executor::Host;
use hod_runner_proto::connect::hod::runner::v1::RunnerServiceClient;
use hod_runner_proto::hod::runner::v1 as rp;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::assignment::{self, Control};
use super::identity::{self, Identity};
use crate::Result;

use rp::__buffa::oneof::runner_action;

pub(crate) type Client = RunnerServiceClient<HttpClient>;

/// `hod-runner start`.
#[derive(Args)]
pub(crate) struct RunnerArgs {
    /// Hod server URL
    #[arg(long, env = "HOD_SERVER", value_name = "URL")]
    pub(crate) server: String,
    #[command(flatten)]
    pub(crate) tls: hod_api::TlsArgs,
    /// Name shown for this runner [default: the host name]
    #[arg(long)]
    name: Option<String>,
    /// Comma-separated labels this runner offers; jobs' runs-on must be a
    /// subset [default: the OS and architecture, such as linux,amd64]
    #[arg(long, value_delimiter = ',')]
    labels: Option<Vec<String>>,
    /// Jobs to run at once
    #[arg(long, default_value_t = 1)]
    slots: u32,
    /// Take one job, then exit: the server deregisters the runner when the
    /// job ends. Its key stays in memory, and it registers every time, as
    /// an autoscaler's runners do with one-time registration tokens
    #[arg(long, conflicts_with = "state_dir")]
    ephemeral: bool,
    /// Where jobs' checkouts and workspaces go [default: a hod-runner
    /// directory in the system's temporary directory]
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,
    /// Docker network for job containers, such as host
    #[arg(long, env = "HOD_DOCKER_NETWORK")]
    network: Option<String>,
    /// Run jobs with `docker: true`: each gets a Docker daemon of its own in a
    /// privileged container. Only for runners that run trusted pipelines
    #[arg(long, env = "HOD_RUNNER_ALLOW_DOCKER")]
    allow_docker: bool,
    /// Image of the Docker daemon `docker: true` jobs get
    #[arg(long, value_name = "IMAGE", env = "HOD_DIND_IMAGE", default_value = hod_executor::DIND_IMAGE)]
    dind_image: String,
    /// Image for jobs without image: [default: the engine's, debian:12-slim]
    #[arg(long, value_name = "IMAGE")]
    default_image: Option<String>,
    /// Where the runner keeps its identity (its ID and key) [default:
    /// $XDG_STATE_HOME/hod/runner]
    #[arg(long, env = "HOD_RUNNER_STATE_DIR", value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Comma-separated URL schemes jobs' repositories may be cloned with
    #[arg(
        long,
        env = "HOD_GIT_PROTOCOLS",
        value_delimiter = ',',
        default_value = "https"
    )]
    git_protocols: Vec<String>,
}

/// What the supervisor and its job tasks share.
pub(crate) struct Shared {
    client: RwLock<Arc<Client>>,
    /// The server's URL.
    server: String,
    pub(crate) http: reqwest::Client,
    pub(crate) work_dir: PathBuf,
    pub(crate) network: String,
    pub(crate) allow_docker: bool,
    pub(crate) dind_image: String,
    pub(crate) default_image: String,
    pub(crate) git_protocols: Vec<String>,
    /// The CA the server's certificate is checked with, if not a system one:
    /// for git too.
    pub(crate) ca_cert: Option<PathBuf>,
    /// This binary, to start `hod-runner job`.
    pub(crate) exe: PathBuf,
    /// What job processes clean up their Docker resources under: the
    /// runner's ID while it is kept in a state directory, so a restarted
    /// runner container sweeps what its past life left. Empty for an
    /// ephemeral runner: the host's.
    pub(crate) cleanup_scope: String,
}

impl Shared {
    /// The server client with the runner's current access token.
    pub(crate) fn client(&self) -> Arc<Client> {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// A server client for one job's RPCs, with its job token.
    pub(crate) fn job_client(&self, job_token: &str) -> Result<Client> {
        if job_token.is_empty() {
            return Err(anyhow::anyhow!("the assignment has no job token"));
        }
        client(&self.server, Some(job_token))
    }
}

/// A job running here.
struct Running {
    name: String,
    lease: u64,
    /// How long stopping it can take: SIGTERM, then SIGKILL after this.
    grace: Duration,
    /// When to stop it unless a `Sync` renews its lease.
    deadline: Instant,
    control: watch::Sender<Control>,
}

/// On top of the grace period, time for SIGKILL and for the clocks of the
/// runner and the server to disagree a little.
const FENCE_MARGIN: Duration = Duration::from_secs(2);

/// When to stop a job whose lease was last renewed by a `Sync` sent at
/// `sent` for `ttl`: early enough that stopping it, which takes up to
/// `grace`, is over before the lease runs out on the server. At most a third
/// of the lease is set aside, so short test leases still leave time for the
/// next `Sync`.
fn lease_deadline(sent: Instant, ttl: Duration, grace: Duration) -> Instant {
    sent + ttl - (grace + FENCE_MARGIN).min(ttl / 3)
}

pub(crate) fn run(args: RunnerArgs) -> Result<ExitCode> {
    // Assignments carry the secrets released to jobs: no core dumps, and no
    // ptrace or /proc/<pid>/mem for other processes of the same user.
    crate::no_dumps().context("disabling core dumps")?;
    // Needed only to register: a runner with a saved identity starts without.
    let token = std::env::var("HOD_RUNNER_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let server = args.server.trim_end_matches('/').to_string();
    args.tls
        .check_url(&server)
        .map_err(|e| anyhow::anyhow!("--server {e}"))?;
    let tls = args.tls.client_config().map_err(anyhow::Error::msg)?;
    // Before any client is built: every one of them uses it.
    let _ = TLS.set(tls);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(supervise(args, server, token))
}

/// The TLS config for the server, set once at start.
static TLS: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();

fn client(server: &str, credential: Option<&str>) -> Result<Client> {
    let mut config = ClientConfig::new(server.parse()?);
    if let Some(c) = credential {
        config = config.with_default_header("authorization", format!("Bearer {c}"));
    }
    let http = match TLS.get() {
        Some(tls) if server.starts_with("https://") => HttpClient::with_tls(tls.clone()),
        _ => HttpClient::plaintext(),
    };
    Ok(RunnerServiceClient::new(http, config))
}

/// How often the runner removes what killed job processes left in Docker.
const ORPHAN_SWEEP: Duration = Duration::from_secs(300);

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Forgets a job whose task ended, unless a newer lease of it replaced the
/// task: the same job given to this runner again while its fenced task was
/// still stopping.
fn ended(jobs: &mut HashMap<String, Running>, job: &str, lease: u64) {
    if jobs.get(job).is_some_and(|r| r.lease == lease) {
        jobs.remove(job);
    }
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "hod-runner".into())
}

/// What this runner is, for the server.
fn runner_info(args: &RunnerArgs, labels: &[String]) -> rp::RunnerInfo {
    rp::RunnerInfo {
        name: args.name.clone().unwrap_or_else(host_name),
        labels: labels.to_vec(),
        os: std::env::consts::OS.into(),
        arch: Host::arch_label().into(),
        version: crate::VERSION.into(),
        slots: args.slots.max(1),
        capabilities: capabilities(args.allow_docker),
        ..Default::default()
    }
}

/// How long until `c` expires.
fn lifetime(c: Option<&rp::Credential>) -> Duration {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let exp = c.map_or(0, |c| u128::try_from(c.expires_at_ms).unwrap_or(0));
    Duration::from_millis(u64::try_from(exp.saturating_sub(now_ms)).unwrap_or(u64::MAX))
}

/// A runner identity with a client carrying a current access token.
struct Session {
    identity: Identity,
    client: Client,
    /// When to get the next access token: two thirds into this one's life.
    refresh_at: Instant,
}

impl Session {
    fn new(identity: Identity, server: &str, c: Option<&rp::Credential>) -> Result<Session> {
        let token = c.map(|c| c.token.as_str()).unwrap_or_default();
        Ok(Session {
            identity,
            client: client(server, Some(token))?,
            refresh_at: Instant::now() + lifetime(c) * 2 / 3,
        })
    }
}

/// What getting an access token came to.
enum Refreshed {
    Ok(Box<Session>),
    /// The server refused the key, saying why: the runner was deregistered,
    /// or offline for too long.
    Refused(Identity, String),
    /// The server couldn't be reached; try again later.
    Failed(Identity, String),
}

/// Gets an access token for `identity`.
async fn refresh(server: &str, identity: Identity, info: &rp::RunnerInfo) -> Result<Refreshed> {
    let req = rp::GetAccessTokenRequest {
        assertion: identity.assertion()?,
        info: buffa::MessageField::some(info.clone()),
        ..Default::default()
    };
    let call = CallOptions::default().with_timeout(RPC_TIMEOUT);
    Ok(
        match client(server, None)?
            .get_access_token_with_options(req, call)
            .await
        {
            Ok(r) => {
                let r = r.into_owned();
                Refreshed::Ok(Box::new(Session::new(
                    identity,
                    server,
                    r.credential.as_option(),
                )?))
            }
            Err(e) if e.code == ErrorCode::Unauthenticated => {
                let why = e.message.unwrap_or_else(|| e.code.as_str().to_string());
                Refreshed::Refused(identity, why)
            }
            // Signed with this runner's key, but not usable now: the server
            // says why (most often this machine's clock). The key is fine.
            Err(e) => Refreshed::Failed(identity, e.to_string()),
        },
    )
}

/// How long `GetAccessToken` and `RegisterRunner` may take: a hung call
/// mustn't hold up the next Sync for long.
const RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a runner whose key the server refused can't register again: no
/// registration token. Its identity stays where it is, so a restart works
/// once the cause is fixed.
fn refused_without_token(
    server: &str,
    id: &Identity,
    why: &str,
    dir: &std::path::Path,
) -> anyhow::Error {
    anyhow::anyhow!(
        "{server} refused runner {}'s key ({why}). Its identity in {} is kept; set HOD_RUNNER_TOKEN to a registration token to register it again",
        id.runner_id,
        dir.display()
    )
}

/// Registers a new identity with the registration token, retrying while the
/// server is unreachable, and saves it in `state_dir` (`None`: an ephemeral
/// runner, which keeps it in memory), over the old one only once the
/// server has registered it.
async fn register(
    server: &str,
    token: Option<&str>,
    state_dir: Option<&std::path::Path>,
    info: &rp::RunnerInfo,
) -> Result<Session> {
    let token = token.ok_or_else(|| match state_dir {
        Some(dir) => format!(
            "this runner has no identity on {server} (none in {}); set HOD_RUNNER_TOKEN to a registration token to register it",
            dir.display()
        ),
        None => "an ephemeral runner registers every time: set HOD_RUNNER_TOKEN".to_string(),
    }).map_err(anyhow::Error::msg)?;
    let key = Identity::new_key()?;
    let req = rp::RegisterRunnerRequest {
        registration_token: token.into(),
        public_key: key.verifying_key().to_bytes().to_vec(),
        info: buffa::MessageField::some(info.clone()),
        ephemeral: state_dir.is_none(),
        ..Default::default()
    };
    let anon = client(server, None)?;
    let mut wait = Duration::from_secs(1);
    loop {
        let call = CallOptions::default().with_timeout(RPC_TIMEOUT);
        match anon.register_runner_with_options(req.clone(), call).await {
            Ok(r) => {
                let r = r.into_owned();
                let identity = Identity::new(r.runner_id.clone(), r.audience.clone(), key);
                if let Some(dir) = state_dir {
                    identity.save(dir, server)?;
                }
                return Session::new(identity, server, r.credential.as_option());
            }
            Err(e) if e.code == ErrorCode::Unauthenticated => {
                return Err(anyhow::anyhow!("registering with {server}: {e}"));
            }
            Err(e) => {
                eprintln!("hod-runner: registering with {server}: {e}; retrying");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// The saved identity with a fresh access token, or a new identity if there
/// is none or the server refuses it.
async fn connect(
    server: &str,
    token: Option<&str>,
    state_dir: Option<&std::path::Path>,
    info: &rp::RunnerInfo,
) -> Result<Session> {
    let Some(dir) = state_dir else {
        return register(server, token, None, info).await;
    };
    let Some(mut identity) = Identity::load(dir, server)? else {
        return register(server, token, state_dir, info).await;
    };
    let mut wait = Duration::from_secs(1);
    loop {
        match refresh(server, identity, info).await? {
            Refreshed::Ok(s) => return Ok(*s),
            Refreshed::Refused(id, why) => {
                if token.is_none() {
                    return Err(refused_without_token(server, &id, &why, dir));
                }
                eprintln!(
                    "hod-runner: {server} refused runner {}'s key ({why}); registering again",
                    id.runner_id
                );
                return register(server, token, state_dir, info).await;
            }
            Refreshed::Failed(id, e) => {
                eprintln!("hod-runner: getting an access token from {server}: {e}; retrying");
                identity = id;
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(30));
            }
        }
    }
}

async fn supervise(args: RunnerArgs, server: String, token: Option<String>) -> Result<ExitCode> {
    let mut sup = Supervisor::start(&args, server, token).await?;
    // What killed job processes left in Docker, at start and from time to
    // time: a job process that didn't stop within its grace gets SIGKILL
    // and can't clean up (execution.md, section 6).
    let sweeper = tokio::spawn(async {
        let mut every = tokio::time::interval(ORPHAN_SWEEP);
        loop {
            every.tick().await;
            let n = tokio::task::spawn_blocking(|| hod_executor::Docker::new().remove_orphans())
                .await
                .unwrap_or(0);
            if n > 0 {
                eprintln!(
                    "hod-runner: removed {n} containers, networks or volumes that killed jobs left"
                );
            }
        }
    });
    let _sweeper = AbortOnDrop(sweeper);
    loop {
        match sup.sync().await {
            Ok(true) => {}
            Ok(false) => break,
            // Such as a refused key and no registration token: stop the
            // jobs first, as a second Ctrl-C does, so their processes (and
            // host steps) don't outlive the runner.
            Err(e) => {
                sup.stops = sup.stops.max(2);
                sup.shut_down().await;
                return Err(e);
            }
        }
    }
    Ok(sup.shut_down().await)
}

/// The runner's state between Syncs.
struct Supervisor {
    server: String,
    /// The registration token, to register again if the server forgot us.
    token: Option<String>,
    /// Where the identity is kept; `None` for an ephemeral runner.
    state_dir: Option<PathBuf>,
    info: rp::RunnerInfo,
    slots: u32,
    ephemeral: bool,
    shared: Arc<Shared>,
    runner_id: String,
    /// When to renew the access token.
    refresh_at: Instant,
    /// `None` only while it is being renewed.
    identity: Option<Identity>,
    jobs: HashMap<String, Running>,
    /// A task that ended, with its lease: a newer task for the same job may
    /// have replaced it in `jobs` meanwhile.
    done_tx: mpsc::UnboundedSender<(String, u64)>,
    done_rx: mpsc::UnboundedReceiver<(String, u64)>,
    sigint: Signal,
    sigterm: Signal,
    /// Ctrl-C or SIGTERM: once takes no new jobs, twice abandons them.
    stops: u32,
    /// An ephemeral runner exits once its one job is done.
    took_one: bool,
    /// The server refused this ephemeral runner's key after it took its
    /// job: it retires one when its job completes, which can be before the
    /// job's task here has ended. It never registers again (it may take one
    /// job only, and its token was likely one-time), and exits once the job
    /// has.
    retired: bool,
    /// How long to wait after a failed Sync.
    backoff: Duration,
    /// Checks the running jobs' leases.
    watchdog: tokio::time::Interval,
}

impl Supervisor {
    /// Connects to `server`: with the saved identity, or by registering.
    async fn start(args: &RunnerArgs, server: String, token: Option<String>) -> Result<Supervisor> {
        let labels = args
            .labels
            .clone()
            .unwrap_or_else(|| vec![Host::os_label().to_string(), Host::arch_label().to_string()]);
        let work_dir = args
            .work_dir
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("hod-runner"));
        std::fs::create_dir_all(&work_dir).with_context(|| work_dir.display().to_string())?;
        let state_dir = match (&args.state_dir, args.ephemeral) {
            (_, true) => None,
            (Some(d), false) => Some(d.clone()),
            (None, false) => Some(identity::default_state_dir()?),
        };
        let info = runner_info(args, &labels);
        let session = connect(&server, token.as_deref(), state_dir.as_deref(), &info).await?;
        let runner_id = session.identity.runner_id.clone();
        // The ID at start, even if the runner registers again later: what
        // it left under this one is still swept.
        let cleanup_scope = if state_dir.is_some() {
            hod_executor::set_cleanup_scope(&runner_id);
            runner_id.clone()
        } else {
            String::new()
        };
        eprintln!(
            "hod-runner: connected to {server} as {runner_id} (labels {}, {} slot{}{})",
            labels.join(","),
            args.slots,
            if args.slots == 1 { "" } else { "s" },
            if args.allow_docker {
                ", docker: true jobs allowed"
            } else {
                ""
            }
        );
        let shared = Arc::new(Shared {
            client: RwLock::new(Arc::new(session.client)),
            server: server.clone(),
            http: hod_tls::http(TLS.get().cloned())?
                .connect_timeout(Duration::from_secs(10))
                .build()?,
            ca_cert: args.tls.ca_cert.clone(),
            work_dir,
            network: args.network.clone().unwrap_or_default(),
            allow_docker: args.allow_docker,
            dind_image: args.dind_image.clone(),
            default_image: args.default_image.clone().unwrap_or_default(),
            git_protocols: args.git_protocols.clone(),
            exe: std::env::current_exe()?,
            cleanup_scope,
        });
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Ok(Supervisor {
            server,
            token,
            state_dir,
            info,
            slots: args.slots,
            ephemeral: args.ephemeral,
            shared,
            runner_id,
            refresh_at: session.refresh_at,
            identity: Some(session.identity),
            jobs: HashMap::new(),
            done_tx,
            done_rx,
            sigint: signal(SignalKind::interrupt())?,
            sigterm: signal(SignalKind::terminate())?,
            stops: 0,
            took_one: false,
            retired: false,
            backoff: Duration::from_secs(1),
            watchdog: tokio::time::interval(Duration::from_millis(500)),
        })
    }

    /// One Sync with the server, then what it asks for. Returns whether to
    /// go on.
    async fn sync(&mut self) -> Result<bool> {
        while let Ok((job, lease)) = self.done_rx.try_recv() {
            ended(&mut self.jobs, &job, lease);
        }
        let draining = self.stops > 0 || self.took_one;
        if draining && self.jobs.is_empty() {
            return Ok(false);
        }
        if self.retired {
            // No more Syncs: wait for the job to end, or for its lease to
            // run out (the watchdog stops it then).
            self.wait(Duration::from_secs(5)).await;
            return Ok(self.stops <= 1);
        }
        if Instant::now() >= self.refresh_at {
            // Before the request is made: renewing can take a while, during
            // which jobs end, are fenced or the runner is stopped, and
            // registering again changes its ID. The next round sees all that.
            self.renew().await?;
            return Ok(self.stops <= 1);
        }
        let free = if draining {
            0
        } else {
            self.slots
                .saturating_sub(u32::try_from(self.jobs.len()).unwrap_or(u32::MAX))
        };
        let req = rp::SyncRequest {
            runner_id: self.runner_id.clone(),
            free_slots: free,
            running: self
                .jobs
                .iter()
                .map(|(id, r)| rp::RunningJob {
                    job_id: id.clone(),
                    lease: r.lease,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let sent = Instant::now();
        let listed: Vec<String> = self.jobs.keys().cloned().collect();
        let Some(reply) = self.call(req).await else {
            return Ok(false);
        };
        let wait = match reply {
            Ok(r) => {
                self.backoff = Duration::from_secs(1);
                self.apply(r, sent, &listed, free)
            }
            Err(e) if e.code == ErrorCode::Unauthenticated => {
                eprintln!("hod-runner: the server refused the access token; getting a new one");
                self.refresh_at = Instant::now();
                None
            }
            Err(e) => {
                eprintln!(
                    "hod-runner: syncing with {}: {e}; retrying in {}s",
                    self.server,
                    self.backoff.as_secs()
                );
                let wait = self.backoff;
                self.backoff = (self.backoff * 2).min(Duration::from_secs(10));
                Some(wait)
            }
        };
        if let Some(wait) = wait {
            self.wait(wait).await;
        }
        Ok(self.stops <= 1)
    }

    /// Renews the access token, and the identity with it if the server
    /// refused it, except for an ephemeral runner that took its job: then
    /// it has been retired. Meanwhile it keeps watching leases and signals,
    /// as a Sync does: registering again can take a while, and a job whose
    /// lease runs out must still be stopped (bug sweep 2026-11-29, #25).
    /// Stopped twice meanwhile, it gives up.
    async fn renew(&mut self) -> Result<()> {
        let Some(id) = self.identity.take() else {
            // Given up on while stopping: nothing more to renew.
            return Ok(());
        };
        // In a block of its own, so the call's borrows end before `retire`.
        let renewed = {
            let renewing = renew(
                &self.server,
                id,
                &self.info,
                &self.shared,
                self.token.as_deref(),
                self.state_dir.as_deref(),
                !self.took_one,
            );
            let watching = during(
                renewing,
                &mut self.watchdog,
                &mut self.jobs,
                &mut self.sigint,
                &mut self.sigterm,
                &mut self.stops,
            );
            match watching.await {
                Some(r) => r?,
                None => return Ok(()),
            }
        };
        match renewed {
            Renewed::Ok(id, at) => {
                self.runner_id.clone_from(&id.runner_id);
                self.identity = Some(id);
                self.refresh_at = at;
            }
            Renewed::Retired(id) => {
                self.identity = Some(id);
                self.retire();
            }
        }
        Ok(())
    }

    /// Stops syncing: the server forgot this ephemeral runner after it took
    /// its job.
    fn retire(&mut self) {
        if !self.retired {
            eprintln!(
                "hod-runner: the server retired this ephemeral runner after its job; exiting once the job has ended"
            );
        }
        self.retired = true;
    }

    /// Sends `req`. While the call is out (a long poll can take 30 s), keeps
    /// watching leases and signals. `None` if stopped twice meanwhile.
    async fn call(
        &mut self,
        req: rp::SyncRequest,
    ) -> Option<std::result::Result<rp::SyncResponse, connectrpc::ConnectError>> {
        let client = self.shared.client();
        let call = client.sync_with_options(
            req,
            CallOptions::default().with_timeout(Duration::from_secs(75)),
        );
        let r = during(
            call,
            &mut self.watchdog,
            &mut self.jobs,
            &mut self.sigint,
            &mut self.sigterm,
            &mut self.stops,
        )
        .await?;
        Some(r.map(|r| r.into_owned()))
    }

    /// Carries out a Sync's answer to a request sent at `sent`, listing the
    /// jobs `listed`, with `free` slots. Returns how long to wait before the
    /// next Sync, if at all.
    fn apply(
        &mut self,
        r: rp::SyncResponse,
        sent: Instant,
        listed: &[String],
        free: u32,
    ) -> Option<Duration> {
        let ttl = Duration::from_millis(r.lease_ttl_ms);
        for id in listed {
            if let Some(j) = self.jobs.get_mut(id) {
                j.deadline = lease_deadline(sent, ttl, j.grace);
            }
        }
        let mut cancelling = false;
        for action in r.actions {
            match action.action {
                Some(runner_action::Action::RunJob(a)) => self.start_job(*a, sent, ttl),
                Some(runner_action::Action::CancelJob(c)) => {
                    cancelling = true;
                    if let Some(j) = self.jobs.get(&c.job_id) {
                        eprintln!("hod-runner: cancelling {}: {}", j.name, c.reason);
                        let _ = j.control.send(Control::Cancel);
                    }
                }
                Some(runner_action::Action::Stop(s)) => {
                    eprintln!("hod-runner: the server asked to stop: {}", s.reason);
                    self.stops = self.stops.max(1);
                }
                None => {}
            }
        }
        // With a free slot, the server already waited for work (or handed
        // some out): sync again at once. Not when it answered at once to
        // cancel a job, which it does again on every Sync until the job has
        // stopped: then wait a moment. Otherwise come back for the
        // heartbeat. A job ending cuts either wait short.
        if free == 0 || self.stops > 0 {
            Some(Duration::from_millis(r.next_sync_ms.max(100)))
        } else if cancelling {
            Some(Duration::from_secs(1))
        } else {
            None
        }
    }

    /// Starts the job `a` on a task of its own, under a lease the server
    /// granted for `ttl` from `sent`.
    fn start_job(&mut self, a: rp::JobAssignment, sent: Instant, ttl: Duration) {
        self.took_one = self.ephemeral;
        let (control, rx) = watch::channel(Control::Run);
        let grace = assignment::grace(&a);
        self.jobs.insert(
            a.job_id.clone(),
            Running {
                name: assignment::job_name(&a).to_string(),
                lease: a.lease,
                grace,
                deadline: lease_deadline(sent, ttl, grace),
                control,
            },
        );
        let (shared, done) = (self.shared.clone(), self.done_tx.clone());
        let (id, lease) = (a.job_id.clone(), a.lease);
        tokio::spawn(async move {
            assignment::run(shared, a, rx).await;
            let _ = done.send((id, lease));
        });
    }

    /// Waits `wait` before the next Sync, or until a job ends or the
    /// runner is stopped twice, watching leases and signals.
    async fn wait(&mut self, wait: Duration) {
        let until = Instant::now() + wait;
        let done_rx = &mut self.done_rx;
        // A closed channel disables its branch: then only the sleep ends it.
        let waiting = async move {
            tokio::select! {
                () = tokio::time::sleep_until(until) => None,
                Some(done) = done_rx.recv() => Some(done),
            }
        };
        let ended_job = during(
            waiting,
            &mut self.watchdog,
            &mut self.jobs,
            &mut self.sigint,
            &mut self.sigterm,
            &mut self.stops,
        )
        .await;
        if let Some(Some((job, lease))) = ended_job {
            ended(&mut self.jobs, &job, lease);
        }
    }

    /// Exits: once every job is done, or after stopping them without
    /// completing them when stopped twice.
    async fn shut_down(mut self) -> ExitCode {
        if self.stops <= 1 {
            eprintln!("hod-runner: stopped");
            return ExitCode::SUCCESS;
        }
        for j in self.jobs.values() {
            let _ = j.control.send(Control::Abandon);
        }
        while !self.jobs.is_empty() {
            match self.done_rx.recv().await {
                Some((job, lease)) => ended(&mut self.jobs, &job, lease),
                None => break,
            }
        }
        ExitCode::from(130)
    }
}

/// What renewing the access token came to.
enum Renewed {
    /// The identity, and when to renew next.
    Ok(Identity, Instant),
    /// The server refused the key, and the runner may not register again.
    Retired(Identity),
}

/// Gets a new access token and puts it in the shared client: with the same
/// identity, or, if the server refused it and `register_again`, a new one.
async fn renew(
    server: &str,
    identity: Identity,
    info: &rp::RunnerInfo,
    shared: &Shared,
    token: Option<&str>,
    state_dir: Option<&std::path::Path>,
    register_again: bool,
) -> Result<Renewed> {
    let session = match refresh(server, identity, info).await? {
        Refreshed::Ok(s) => *s,
        Refreshed::Refused(id, _) if !register_again => return Ok(Renewed::Retired(id)),
        Refreshed::Refused(id, why) => {
            if let (None, Some(dir)) = (token, state_dir) {
                return Err(refused_without_token(server, &id, &why, dir));
            }
            eprintln!(
                "hod-runner: {server} refused runner {}'s key ({why}); registering again (the server gives the jobs it was running to another runner)",
                id.runner_id
            );
            register(server, token, state_dir, info).await?
        }
        Refreshed::Failed(id, e) => {
            // The current token may still be good: carry on, retry soon.
            eprintln!("hod-runner: getting an access token from {server}: {e}; retrying in 10s");
            return Ok(Renewed::Ok(id, Instant::now() + Duration::from_secs(10)));
        }
    };
    *shared.client.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(session.client);
    Ok(Renewed::Ok(session.identity, session.refresh_at))
}

/// Waits for `fut` while watching leases and signals, as every wait of
/// the supervisor must: a job whose lease runs out is stopped
/// ([`fence`]) however long a call takes (bug sweep 2026-11-29, #25).
/// `None` if the runner was stopped twice meanwhile, `fut` then dropped.
async fn during<T>(
    fut: impl Future<Output = T>,
    watchdog: &mut tokio::time::Interval,
    jobs: &mut HashMap<String, Running>,
    sigint: &mut Signal,
    sigterm: &mut Signal,
    stops: &mut u32,
) -> Option<T> {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            r = &mut fut => return Some(r),
            _ = watchdog.tick() => fence(jobs),
            _ = sigint.recv() => stop(stops, jobs),
            _ = sigterm.recv() => stop(stops, jobs),
        }
        if *stops > 1 {
            return None;
        }
    }
}

/// Stops jobs whose leases ran out without a successful `Sync`.
fn fence(jobs: &mut HashMap<String, Running>) {
    let now = Instant::now();
    for j in jobs.values() {
        if now >= j.deadline && *j.control.borrow() == Control::Run {
            eprintln!(
                "hod-runner: lost contact with the server; stopping {} so it can't run twice",
                j.name
            );
            let _ = j.control.send(Control::Abandon);
        }
    }
}

fn stop(stops: &mut u32, jobs: &HashMap<String, Running>) {
    *stops += 1;
    if *stops == 1 && !jobs.is_empty() {
        eprintln!(
            "hod-runner: taking no new jobs; waiting for {} running (Ctrl-C again to stop them)",
            jobs.len()
        );
    } else if *stops == 1 {
        eprintln!("hod-runner: stopping");
    }
}

/// What this runner offers jobs: the Docker executor, and Docker daemons for
/// `docker: true` jobs (`dind`) when allowed.
fn capabilities(allow_docker: bool) -> Vec<String> {
    let mut caps = vec!["docker".to_string()];
    if allow_docker {
        caps.push(hod_api::CAPABILITY_DIND.to_string());
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signals reach the whole process: under `cargo test` (one process),
    /// tests that send or watch SIGUSR1/SIGUSR2 take turns.
    static SIGNALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn running(deadline: Instant) -> (Running, watch::Receiver<Control>) {
        let (control, rx) = watch::channel(Control::Run);
        let job = Running {
            name: "j".into(),
            lease: 1,
            grace: Duration::from_secs(1),
            deadline,
            control,
        };
        (job, rx)
    }

    /// While a call is out, a job whose lease ran out is stopped, one
    /// whose lease holds is left alone, and the call's answer comes back.
    #[tokio::test]
    async fn waiting_still_fences_jobs_whose_lease_ran_out() {
        let _one_at_a_time = SIGNALS.lock().await;
        let mut watchdog = tokio::time::interval(Duration::from_millis(10));
        let (late, _late_rx) = running(Instant::now() - Duration::from_secs(1));
        let (fine, _fine_rx) = running(Instant::now() + Duration::from_secs(3600));
        let mut jobs = HashMap::from([("late".to_string(), late), ("fine".to_string(), fine)]);
        let mut sigint = signal(SignalKind::user_defined1()).unwrap();
        let mut sigterm = signal(SignalKind::user_defined2()).unwrap();
        let mut stops = 0;
        let call = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            7
        };
        let r = during(
            call,
            &mut watchdog,
            &mut jobs,
            &mut sigint,
            &mut sigterm,
            &mut stops,
        )
        .await;
        assert_eq!(r, Some(7));
        assert_eq!(*jobs["late"].control.borrow(), Control::Abandon);
        assert_eq!(*jobs["fine"].control.borrow(), Control::Run);
    }

    /// Stopped twice while a call is out, it gives up on the call.
    #[tokio::test]
    async fn waiting_gives_up_when_stopped_twice() {
        struct Dropped(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _one_at_a_time = SIGNALS.lock().await;
        let mut watchdog = tokio::time::interval(Duration::from_secs(3600));
        let mut jobs = HashMap::new();
        let mut sigint = signal(SignalKind::user_defined1()).unwrap();
        let mut sigterm = signal(SignalKind::user_defined2()).unwrap();
        let mut stops = 0;
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = Dropped(dropped.clone());
        let call = async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        };
        // Two different signals: two of one kind can merge into one stop.
        tokio::spawn(async {
            for sig in [rustix::process::Signal::USR1, rustix::process::Signal::USR2] {
                tokio::time::sleep(Duration::from_millis(50)).await;
                rustix::process::kill_process(rustix::process::getpid(), sig).unwrap();
            }
        });
        let r = during(
            call,
            &mut watchdog,
            &mut jobs,
            &mut sigint,
            &mut sigterm,
            &mut stops,
        )
        .await;
        assert_eq!(r, None);
        assert_eq!(stops, 2);
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn jobs_stop_before_their_lease_runs_out_on_the_server() {
        let sent = Instant::now();
        let s = |d: Instant| (d - sent).as_secs_f64();
        // The defaults: a 60 s lease and a 10 s grace stop the job at 48 s.
        let d = lease_deadline(sent, Duration::from_secs(60), Duration::from_secs(10));
        assert_eq!(s(d), 48.0);
        // A short lease (the tests'): at most a third is set aside.
        let d = lease_deadline(sent, Duration::from_secs(3), Duration::from_secs(2));
        assert_eq!(s(d), 2.0);
    }
}
