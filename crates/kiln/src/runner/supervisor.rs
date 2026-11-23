//! `kiln runner`: the supervisor (runner-protocol.md, sections 2, 3, 5, 10).
//! It registers with the server once, keeping its identity in its state
//! directory (identity.rs), then syncs in a loop: each `Sync` reports the
//! jobs it runs, renewing their leases, and brings back jobs to start and
//! jobs to cancel. Each job runs in its own task (task.rs) and process.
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

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use clap::Args;
use connectrpc::ErrorCode;
use connectrpc::client::{CallOptions, ClientConfig, HttpClient};
use kiln_executor::Host;
use kiln_pipeline::ir;
use kiln_proto::connect::kiln::v1::RunnerServiceClient;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::identity::{self, Identity};
use super::task::{self, Control};
use crate::Result;

use ir::__buffa::oneof::runner_action;

pub(crate) type Client = RunnerServiceClient<HttpClient>;

/// `kiln runner`.
#[derive(Args)]
pub(crate) struct RunnerArgs {
    /// The server's URL: the global `--server`.
    #[arg(skip)]
    pub(crate) server: String,
    /// The global TLS flags.
    #[arg(skip)]
    pub(crate) tls: crate::tls::TlsArgs,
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
    /// Where jobs' checkouts and workspaces go [default: a kiln-runner
    /// directory in the system's temporary directory]
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,
    /// Docker network for job containers, such as host
    #[arg(long, env = "KILN_DOCKER_NETWORK")]
    network: Option<String>,
    /// Run jobs with `docker: true`: each gets a Docker daemon of its own in a
    /// privileged container. Only for runners that run trusted pipelines
    #[arg(long, env = "KILN_RUNNER_ALLOW_DOCKER")]
    allow_docker: bool,
    /// Image of the Docker daemon `docker: true` jobs get
    #[arg(long, value_name = "IMAGE", default_value = kiln_executor::DIND_IMAGE)]
    dind_image: String,
    /// Image for jobs without image: [default: the engine's, debian:12-slim]
    #[arg(long, value_name = "IMAGE")]
    default_image: Option<String>,
    /// Where the runner keeps its identity (its ID and key) [default:
    /// $XDG_STATE_HOME/kiln/runner]
    #[arg(long, env = "KILN_RUNNER_STATE_DIR", value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Comma-separated URL schemes jobs' repositories may be cloned with
    #[arg(
        long,
        env = "KILN_GIT_PROTOCOLS",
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
    /// This binary, to start `kiln runner job`.
    pub(crate) exe: PathBuf,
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
        client(&self.server, Some(job_token))
    }
}

/// A job running here.
struct Running {
    name: String,
    lease_id: String,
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
    // Needed only to register: a runner with a saved identity starts without.
    let token = std::env::var("KILN_RUNNER_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let server = args.server.trim_end_matches('/').to_string();
    args.tls
        .check_url(&server)
        .map_err(|e| format!("--server {e}"))?;
    let tls = args.tls.client_config()?;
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
fn ended(jobs: &mut HashMap<String, Running>, job: &str, lease: &str) {
    if jobs.get(job).is_some_and(|r| r.lease_id == lease) {
        jobs.remove(job);
    }
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "kiln-runner".into())
}

/// What this runner is, for the server.
fn runner_info(args: &RunnerArgs, labels: &[String]) -> ir::RunnerInfo {
    ir::RunnerInfo {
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
fn lifetime(c: Option<&ir::Credential>) -> Duration {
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
    fn new(identity: Identity, server: &str, c: Option<&ir::Credential>) -> Result<Session> {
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
    /// The server refused the key: the runner was deregistered or is gone.
    Refused(Identity),
    /// The server couldn't be reached; try again later.
    Failed(Identity, String),
}

/// Gets an access token for `identity`.
async fn refresh(server: &str, identity: Identity, info: &ir::RunnerInfo) -> Result<Refreshed> {
    let req = ir::GetAccessTokenRequest {
        assertion: identity.assertion()?,
        info: buffa::MessageField::some(info.clone()),
        ..Default::default()
    };
    Ok(match client(server, None)?.get_access_token(req).await {
        Ok(r) => {
            let r = r.into_owned();
            Refreshed::Ok(Box::new(Session::new(
                identity,
                server,
                r.credential.as_option(),
            )?))
        }
        Err(e) if e.code == ErrorCode::Unauthenticated => Refreshed::Refused(identity),
        Err(e) => Refreshed::Failed(identity, e.to_string()),
    })
}

/// Registers a new identity with the registration token, retrying while the
/// server is unreachable, and saves it in `state_dir` (`None`: an ephemeral
/// runner, which keeps it in memory).
async fn register(
    server: &str,
    token: Option<&str>,
    state_dir: Option<&std::path::Path>,
    info: &ir::RunnerInfo,
) -> Result<Session> {
    let token = token.ok_or_else(|| match state_dir {
        Some(dir) => format!(
            "this runner has no identity on {server} (none in {}); set KILN_RUNNER_TOKEN to a registration token to register it",
            dir.display()
        ),
        None => "an ephemeral runner registers every time: set KILN_RUNNER_TOKEN".to_string(),
    })?;
    let key = Identity::new_key()?;
    let req = ir::RegisterRunnerRequest {
        registration_token: token.into(),
        public_key: key.verifying_key().to_bytes().to_vec(),
        info: buffa::MessageField::some(info.clone()),
        ephemeral: state_dir.is_none(),
        ..Default::default()
    };
    let anon = client(server, None)?;
    let mut wait = Duration::from_secs(1);
    loop {
        match anon.register_runner(req.clone()).await {
            Ok(r) => {
                let r = r.into_owned();
                let identity = Identity::new(r.runner_id.clone(), r.audience.clone(), key);
                if let Some(dir) = state_dir {
                    identity.save(dir, server)?;
                }
                return Session::new(identity, server, r.credential.as_option());
            }
            Err(e) if e.code == ErrorCode::Unauthenticated => {
                return Err(format!("registering with {server}: {e}").into());
            }
            Err(e) => {
                eprintln!("kiln runner: registering with {server}: {e}; retrying");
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
    info: &ir::RunnerInfo,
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
            Refreshed::Refused(id) => {
                eprintln!(
                    "kiln runner: {server} refused runner {}'s key (deregistered, or gone for too long); registering again",
                    id.runner_id
                );
                Identity::forget(dir);
                return register(server, token, state_dir, info).await;
            }
            Refreshed::Failed(id, e) => {
                eprintln!("kiln runner: getting an access token from {server}: {e}; retrying");
                identity = id;
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(30));
            }
        }
    }
}

async fn supervise(args: RunnerArgs, server: String, token: Option<String>) -> Result<ExitCode> {
    let labels = args
        .labels
        .clone()
        .unwrap_or_else(|| vec![Host::os_label().to_string(), Host::arch_label().to_string()]);
    let work_dir = args
        .work_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("kiln-runner"));
    std::fs::create_dir_all(&work_dir).map_err(|e| format!("{}: {e}", work_dir.display()))?;
    let state_dir = match (&args.state_dir, args.ephemeral) {
        (_, true) => None,
        (Some(d), false) => Some(d.clone()),
        (None, false) => Some(identity::default_state_dir()?),
    };
    let info = runner_info(&args, &labels);
    let session = connect(&server, token.as_deref(), state_dir.as_deref(), &info).await?;
    let mut runner_id = session.identity.runner_id.clone();
    let mut refresh_at = session.refresh_at;
    let mut identity = Some(session.identity);
    let client = session.client;
    eprintln!(
        "kiln runner: connected to {server} as {runner_id} (labels {}, {} slot{}{})",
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
        client: RwLock::new(Arc::new(client)),
        server: server.clone(),
        http: reqwest::Client::builder()
            .use_preconfigured_tls(Arc::unwrap_or_clone(args.tls.client_config()?))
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
    });

    // What killed job processes left in Docker, at start and from time to
    // time: a job process that didn't stop within its grace gets SIGKILL
    // and can't clean up (execution.md, section 6).
    let sweeper = tokio::spawn(async {
        let mut every = tokio::time::interval(ORPHAN_SWEEP);
        loop {
            every.tick().await;
            let n = tokio::task::spawn_blocking(|| kiln_executor::Docker::new().remove_orphans())
                .await
                .unwrap_or(0);
            if n > 0 {
                eprintln!(
                    "kiln runner: removed {n} containers, networks or volumes that killed jobs left"
                );
            }
        }
    });
    let _sweeper = AbortOnDrop(sweeper);

    let mut jobs: HashMap<String, Running> = HashMap::new();
    // A task that ended, with its lease: a newer task for the same job may
    // have replaced it in `jobs` meanwhile.
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(String, String)>();
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut stops = 0;
    // An ephemeral runner exits once its one job is done.
    let mut took_one = false;
    let mut backoff = Duration::from_secs(1);
    let mut watchdog = tokio::time::interval(Duration::from_millis(500));

    loop {
        while let Ok((job, lease)) = done_rx.try_recv() {
            ended(&mut jobs, &job, &lease);
        }
        if (stops > 0 || took_one) && jobs.is_empty() {
            break;
        }
        let free = if stops > 0 || took_one {
            0
        } else {
            args.slots
                .saturating_sub(u32::try_from(jobs.len()).unwrap_or(u32::MAX))
        };
        let req = ir::SyncRequest {
            runner_id: runner_id.clone(),
            free_slots: free,
            running: jobs
                .iter()
                .map(|(id, r)| ir::RunningJob {
                    job_id: id.clone(),
                    lease_id: r.lease_id.clone(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        if Instant::now() >= refresh_at {
            let id = identity
                .take()
                .expect("the identity is back after each refresh");
            let (id, at) = renew(
                &server,
                id,
                &info,
                &shared,
                token.as_deref(),
                state_dir.as_deref(),
            )
            .await?;
            if id.runner_id != runner_id {
                runner_id = id.runner_id.clone();
            }
            identity = Some(id);
            refresh_at = at;
        }
        let sent = Instant::now();
        let listed: Vec<String> = jobs.keys().cloned().collect();
        let c = shared.client();
        let call = c.sync_with_options(
            req,
            CallOptions::default().with_timeout(Duration::from_secs(75)),
        );
        tokio::pin!(call);
        // While the call is out (a long poll can take 30 s), keep watching
        // leases and signals.
        let reply = loop {
            tokio::select! {
                r = &mut call => break Some(r),
                _ = watchdog.tick() => fence(&mut jobs),
                _ = sigint.recv() => stop(&mut stops, &jobs),
                _ = sigterm.recv() => stop(&mut stops, &jobs),
            }
            if stops > 1 {
                break None;
            }
        };
        let Some(reply) = reply else { break };
        let mut wait = None;
        match reply {
            Ok(r) => {
                backoff = Duration::from_secs(1);
                let r = r.into_owned();
                let ttl = Duration::from_millis(u64::from(r.lease_ttl_ms));
                for id in &listed {
                    if let Some(j) = jobs.get_mut(id) {
                        j.deadline = lease_deadline(sent, ttl, j.grace);
                    }
                }
                let mut cancelling = false;
                for action in r.actions {
                    match action.action {
                        Some(runner_action::Action::RunJob(a)) => {
                            let a = *a;
                            took_one = args.ephemeral;
                            let (control, rx) = watch::channel(Control::Run);
                            let grace = task::grace(&a);
                            jobs.insert(
                                a.job_id.clone(),
                                Running {
                                    name: a.job_name.clone(),
                                    lease_id: a.lease_id.clone(),
                                    grace,
                                    deadline: lease_deadline(sent, ttl, grace),
                                    control,
                                },
                            );
                            let (shared, done, id, lease) = (
                                shared.clone(),
                                done_tx.clone(),
                                a.job_id.clone(),
                                a.lease_id.clone(),
                            );
                            tokio::spawn(async move {
                                task::run(shared, a, rx).await;
                                let _ = done.send((id, lease));
                            });
                        }
                        Some(runner_action::Action::CancelJob(c)) => {
                            cancelling = true;
                            if let Some(j) = jobs.get(&c.job_id) {
                                eprintln!("kiln runner: cancelling {}: {}", j.name, c.reason);
                                let _ = j.control.send(Control::Cancel);
                            }
                        }
                        Some(runner_action::Action::Stop(s)) => {
                            eprintln!("kiln runner: the server asked to stop: {}", s.reason);
                            stops = stops.max(1);
                        }
                        None => {}
                    }
                }
                // With a free slot, the server already waited for work (or
                // handed some out): sync again at once. Not when it answered
                // at once to cancel a job, which it does again on every Sync
                // until the job has stopped: then wait a moment. Otherwise
                // come back for the heartbeat. A job ending cuts either wait
                // short.
                if free == 0 || stops > 0 {
                    wait = Some(Duration::from_millis(u64::from(r.next_sync_ms.max(100))));
                } else if cancelling {
                    wait = Some(Duration::from_secs(1));
                }
            }
            Err(e) if e.code == ErrorCode::Unauthenticated => {
                eprintln!("kiln runner: the server refused the access token; getting a new one");
                refresh_at = Instant::now();
            }
            Err(e) => {
                eprintln!(
                    "kiln runner: syncing with {server}: {e}; retrying in {}s",
                    backoff.as_secs()
                );
                wait = Some(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        }
        if let Some(wait) = wait {
            let until = Instant::now() + wait;
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(until) => break,
                    Some((job, lease)) = done_rx.recv() => {
                        ended(&mut jobs, &job, &lease);
                        break;
                    }
                    _ = watchdog.tick() => fence(&mut jobs),
                    _ = sigint.recv() => stop(&mut stops, &jobs),
                    _ = sigterm.recv() => stop(&mut stops, &jobs),
                }
                if stops > 1 {
                    break;
                }
            }
        }
        if stops > 1 {
            break;
        }
    }

    if stops > 1 {
        // Stop running jobs without completing them; wait for them to go.
        for j in jobs.values() {
            let _ = j.control.send(Control::Abandon);
        }
        while !jobs.is_empty() {
            match done_rx.recv().await {
                Some((job, lease)) => ended(&mut jobs, &job, &lease),
                None => break,
            }
        }
        return Ok(ExitCode::from(130));
    }
    eprintln!("kiln runner: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Gets a new access token and puts it in the shared client: with the same
/// identity, or a new one if the server refused it. Returns the identity and
/// when to renew next.
async fn renew(
    server: &str,
    identity: Identity,
    info: &ir::RunnerInfo,
    shared: &Shared,
    token: Option<&str>,
    state_dir: Option<&std::path::Path>,
) -> Result<(Identity, Instant)> {
    let session = match refresh(server, identity, info).await? {
        Refreshed::Ok(s) => *s,
        Refreshed::Refused(id) => {
            eprintln!(
                "kiln runner: {server} refused runner {}'s key; registering again (its running jobs will be retried)",
                id.runner_id
            );
            if let Some(dir) = state_dir {
                Identity::forget(dir);
            }
            register(server, token, state_dir, info).await?
        }
        Refreshed::Failed(id, e) => {
            // The current token may still be good: carry on, retry soon.
            eprintln!("kiln runner: getting an access token from {server}: {e}; retrying in 10s");
            return Ok((id, Instant::now() + Duration::from_secs(10)));
        }
    };
    *shared.client.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(session.client);
    Ok((session.identity, session.refresh_at))
}

/// Stops jobs whose leases ran out without a successful `Sync`.
fn fence(jobs: &mut HashMap<String, Running>) {
    let now = Instant::now();
    for j in jobs.values() {
        if now >= j.deadline && *j.control.borrow() == Control::Run {
            eprintln!(
                "kiln runner: lost contact with the server; stopping {} so it can't run twice",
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
            "kiln runner: taking no new jobs; waiting for {} running (Ctrl-C again to stop them)",
            jobs.len()
        );
    } else if *stops == 1 {
        eprintln!("kiln runner: stopping");
    }
}

/// What this runner offers jobs: the Docker executor, and Docker daemons for
/// `docker: true` jobs (`dind`) when allowed.
fn capabilities(allow_docker: bool) -> Vec<String> {
    let mut caps = vec!["docker".to_string()];
    if allow_docker {
        caps.push(kiln_api::CAPABILITY_DIND.to_string());
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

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
