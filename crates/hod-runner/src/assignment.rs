//! One job on the runner (runner-protocol.md, sections 4–9): check out its
//! source, start `hod-runner job` in its own process, pass its events to
//! the server in batches, carry out its storage requests, then complete it.
//!
//! The supervisor can tell a task to stop its job in two ways:
//! - [`Control::Cancel`]: the server cancelled it; the job is stopped like
//!   Ctrl-C (SIGTERM, SIGKILL after the grace period) and completed as
//!   cancelled;
//! - [`Control::Abandon`]: the runner lost its lease, or is shutting down
//!   hard; the job is stopped and never completed, and the server decides
//!   what happens to it (it is requeued when the lease expires).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use buffa::{EnumValue, Message, MessageField};
use connectrpc::ErrorCode;
use connectrpc::client::CallOptions;
use hod_api::ReasonCode;
use hod_engine::{StorageError, StorageErrorKind};
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::internal::v1 as pipe;
use hod_runner_proto::hod::runner::v1 as rp;
use pipe::__buffa::oneof::{job_message, storage_reply, storage_request, supervisor_message};
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch};

use super::job_process::outcome;
use super::pipe::{check_len, encode_frame, to_wire as pipe_to_wire};
use super::supervisor::{Client, Shared};
use super::{archive, source};

/// Events are sent at least this often while a job runs.
const FLUSH_EVERY: Duration = Duration::from_millis(500);
/// ... or as soon as this many bytes of events are waiting.
const FLUSH_BYTES: usize = 64 << 10;
/// How long to keep retrying a call that fails for a reason other than the
/// lease, such as the server restarting.
const RETRY_FOR: Duration = Duration::from_secs(120);

/// What the supervisor wants a job's task to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    /// Keep going.
    Run,
    /// The server cancelled the job: stop it and complete it as cancelled.
    Cancel,
    /// Stop the job and don't complete it.
    Abandon,
}

/// How long a job gets to stop after SIGTERM before SIGKILL: the server's
/// cancel grace, at least 1 s.
pub(crate) fn grace(a: &rp::JobAssignment) -> Duration {
    Duration::from_millis(a.cancel_grace_ms.max(1000))
}

/// Runs one assigned job to its end. Never fails: problems end the job as
/// failed, or abandon it when its lease is gone.
pub(crate) async fn run(
    shared: Arc<Shared>,
    mut a: rp::JobAssignment,
    control: watch::Receiver<Control>,
) {
    // Only the job process needs the secret values: they leave the
    // assignment the supervisor keeps, and go once, in JobStart.
    let secrets = Wiped(std::mem::take(&mut a.secrets));
    let job = a.job_id.clone();
    let dir = shared.work_dir.join(format!("{job}-{}", a.attempt));
    // The job's RPCs take its job token, not the runner's access token.
    // Without a client the job can't report anything: its lease runs out
    // and the server ends it as runner_lost.
    let client = match shared.job_client(&a.job_token) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("hod-runner: a client for job {job}: {e}");
            return;
        }
    };
    let mut t = Task {
        shared,
        client,
        a,
        secrets,
        dir,
        events: Vec::new(),
        event_bytes: 0,
        files: Vec::new(),
        control,
        cancelled: false,
        abandoned: false,
    };
    t.run().await;
    let _ = tokio::fs::remove_dir_all(&t.dir).await;
}

struct Task {
    shared: Arc<Shared>,
    /// The server client for this job's RPCs, with its job token, so they
    /// keep working when the runner's access token lapses (ADR-0013).
    client: Arc<Client>,
    a: rp::JobAssignment,
    /// The secrets released to the job, until JobStart takes them.
    secrets: Wiped,
    dir: PathBuf,
    /// Events not yet accepted by the server, in order.
    events: Vec<rp::JobEvent>,
    event_bytes: usize,
    /// File archives uploaded, for `CompleteJob`.
    files: Vec<rp::Blob>,
    control: watch::Receiver<Control>,
    /// The server asked to cancel the job.
    cancelled: bool,
    /// The job is abandoned: it must not be completed.
    abandoned: bool,
}

/// What a storage request asked for, answered: a directory (and, for a
/// dependency cache, whether it is the key asked for), or nothing; a put
/// answers nothing.
type Reply = Result<Option<(PathBuf, bool)>, StorageError>;

/// Secret values, wiped when dropped: a job that ends before its process
/// starts (a failed checkout, a cancel) never hands them on.
struct Wiped(Vec<rp::SecretValue>);

impl Drop for Wiped {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for s in &mut self.0 {
            s.value.zeroize();
        }
    }
}

/// Wipes the secret values in a JobStart once it is sent.
fn wipe_secrets(msg: &mut pipe::SupervisorMessage) {
    use zeroize::Zeroize;
    if let Some(supervisor_message::Message::Start(start)) = msg.message.as_mut()
        && let Some(a) = start.assignment.as_option_mut()
    {
        for s in &mut a.secrets {
            s.value.zeroize();
        }
    }
}

/// The assigned job's name.
pub(crate) fn job_name(a: &rp::JobAssignment) -> &str {
    a.job.as_option().map_or("", |j| j.name.as_str())
}

impl Task {
    async fn run(&mut self) {
        let name = format!("{} (attempt {})", job_name(&self.a), self.a.attempt);
        let cache = match self.a.cache.as_option() {
            Some(c) => format!(
                "cache writes {}, reads {}",
                c.write_scope,
                c.read_scopes.join(", ")
            ),
            None => "no cache".into(),
        };
        eprintln!("hod-runner: running {name}; {cache}");
        let src = self.dir.join("src");
        let source = self.a.source.as_option().cloned().unwrap_or_default();
        if let Err(e) = source::checkout(
            &source::Source {
                url: &source.clone_url,
                proxy_url: &source.proxy_url,
                job_token: &self.a.job_token,
                sha: &source.sha,
                ca_cert: self.shared.ca_cert.as_deref(),
            },
            &src,
            &self.shared.git_protocols,
        )
        .await
        {
            // Nothing ran: the setup log says why.
            let msg = format!("hod: checking out {}: {e}\n", source.clone_url);
            self.events.push(rp::JobEvent {
                seq: 1,
                time_ms: now_ms(),
                event: Some(
                    rp::LogChunk {
                        stream: Some(rp::__buffa::oneof::log_chunk::Stream::Setup(true)),
                        data: msg.into_bytes(),
                        hod: true,
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            });
            self.flush_all().await;
            self.complete(
                outcome(Some(ReasonCode::Checkout)),
                &format!("checkout failed: {e}"),
                1,
                [],
                None,
            )
            .await;
            return;
        }

        if let Err(e) = self.fetch_components().await {
            let msg = format!("hod: fetching the job's components: {e}\n");
            self.events.push(rp::JobEvent {
                seq: 1,
                time_ms: now_ms(),
                event: Some(
                    rp::LogChunk {
                        stream: Some(rp::__buffa::oneof::log_chunk::Stream::Setup(true)),
                        data: msg.into_bytes(),
                        hod: true,
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            });
            self.flush_all().await;
            self.complete(
                outcome(Some(ReasonCode::Setup)),
                &format!("fetching components: {e}"),
                1,
                [],
                None,
            )
            .await;
            return;
        }

        let (outcome, reason, last_seq, outputs, guard) = match self.supervise(&src).await {
            Ok(done) => (
                done.outcome,
                done.reason,
                done.last_seq,
                done.outputs,
                done.guard.into_option(),
            ),
            Err(e) if self.cancelled => (
                outcome(Some(ReasonCode::Cancelled)).into(),
                e,
                self.last_seq(),
                Default::default(),
                None,
            ),
            // The job process died without a result.
            Err(e) => (
                outcome(Some(ReasonCode::RunnerError)).into(),
                e,
                self.last_seq(),
                Default::default(),
                None,
            ),
        };
        self.flush_all().await;
        if self.abandoned {
            eprintln!("hod-runner: stopped {name} without completing it");
            return;
        }
        self.complete(outcome, &reason, last_seq, outputs, guard)
            .await;
        eprintln!(
            "hod-runner: {name} ended: {}",
            match outcome {
                EnumValue::Known(o) => format!("{o:?}"),
                EnumValue::Unknown(n) => format!("unknown outcome {n}"),
            }
        );
    }

    /// Downloads and unpacks the published components the job's steps
    /// use into `<dir>/components/<hex>`, each checked against its digest.
    async fn fetch_components(&self) -> Result<(), String> {
        let root = self.dir.join("components");
        for c in &self.a.components {
            let Some(blob) = c.files.as_option() else {
                return Err(format!("{}: no files", c.digest));
            };
            let hex = c.digest.strip_prefix("sha256:").unwrap_or(&c.digest);
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{:?} isn't a digest", c.digest));
            }
            tokio::fs::create_dir_all(&root)
                .await
                .map_err(|e| format!("{}: {e}", root.display()))?;
            let file = root.join(format!("{hex}.tar.gz"));
            let sha256 = download(&self.shared.http, &blob.url, &file)
                .await
                .map_err(|e| format!("{}: {e}", c.digest))?;
            if sha256 != blob.sha256 {
                return Err(format!(
                    "{}: the download's SHA-256 is {sha256}, not {}",
                    c.digest, blob.sha256
                ));
            }
            let dir = root.join(hex);
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                let files = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                let _ = std::fs::remove_file(&file);
                hod_oci::Artifact {
                    config: Vec::new(),
                    files,
                }
                .unpack(&dir)
                .map_err(|e| hod_api::Chain(&e).to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        Ok(())
    }

    fn last_seq(&self) -> u64 {
        self.events.last().map_or(0, |e| e.seq)
    }

    /// Runs the job process until it reports `JobDone`.
    async fn supervise(&mut self, src: &Path) -> Result<pipe::JobDone, String> {
        let work = self.dir.join("job");
        tokio::fs::create_dir_all(&work)
            .await
            .map_err(|e| format!("{}: {e}", work.display()))?;
        // In a process group of its own, so a terminal's Ctrl-C reaches only
        // the supervisor. Host steps and the docker CLI run in groups of
        // their own: the job process passes SIGTERM on to them and SIGKILLs
        // them just inside the grace (signals.rs), as this SIGKILL reaches
        // only its own group.
        let mut child = Command::new(&self.shared.exe)
            .arg("job")
            // Only the supervisor registers, and nothing in a job talks to
            // the server as admin: the job process gets neither token.
            .env_remove("HOD_RUNNER_TOKEN")
            .env_remove("HOD_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("starting the job process: {e}"))?;
        let group = Group(child.id().and_then(|p| i32::try_from(p).ok()));
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;

        let mut assignment = self.a.clone();
        if assignment.default_image.is_empty() {
            assignment.default_image = self.shared.default_image.clone();
        }
        assignment.secrets = std::mem::take(&mut self.secrets.0);
        let mut start = pipe::SupervisorMessage {
            message: Some(
                pipe::JobStart {
                    assignment: MessageField::some(assignment),
                    source_dir: src.to_string_lossy().into_owned(),
                    work_dir: work.to_string_lossy().into_owned(),
                    network: self.shared.network.clone(),
                    allow_docker: self.shared.allow_docker,
                    dind_image: self.shared.dind_image.clone(),
                    ca_cert: self
                        .shared
                        .ca_cert
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    components_dir: if self.a.components.is_empty() {
                        String::new()
                    } else {
                        self.dir.join("components").to_string_lossy().into_owned()
                    },
                    cleanup_scope: self.shared.cleanup_scope.clone(),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        };
        let sent = write_frame(&mut stdin, &start).await;
        wipe_secrets(&mut start);
        sent.map_err(|e| format!("starting the job: {e}"))?;

        // Read the pipe in its own task: reading a frame isn't safe to
        // interrupt, and the loop below waits on several things at once.
        let (tx, mut rx) = mpsc::channel(256);
        tokio::spawn(read_messages(stdout, tx));

        let grace = grace(&self.a);
        let mut flush = tokio::time::interval(FLUSH_EVERY);
        let mut kill_at: Option<tokio::time::Instant> = None;
        // Storage requests move whole directories to and from blob storage,
        // so each runs in a task of its own: the loop keeps sending events
        // and noticing cancels meanwhile. They stop with the loop.
        let mut storage = tokio::task::JoinSet::new();
        let ctx = Arc::new(StorageCtx {
            shared: self.shared.clone(),
            client: self.client.clone(),
            a: self.a.clone(),
            dir: self.dir.clone(),
        });
        loop {
            let kill = async {
                match kill_at {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(Ok(job_message::Message::Event(e))) => {
                        self.event_bytes += e.encoded_len() as usize;
                        self.events.push(*e);
                        if self.event_bytes >= FLUSH_BYTES {
                            self.flush().await;
                        }
                    }
                    Some(Ok(job_message::Message::Request(r))) => {
                        storage.spawn(ctx.clone().handle(*r));
                    }
                    Some(Ok(job_message::Message::Done(done))) => {
                        let _ = child.wait().await;
                        group.signal(Signal::KILL);
                        return Ok(*done);
                    }
                    Some(Err(e)) => {
                        group.signal(Signal::KILL);
                        return Err(e);
                    }
                    None => {
                        let status = child.wait().await.map_err(|e| e.to_string());
                        group.signal(Signal::KILL);
                        return Err(format!("the job process ended without a result ({})", status?));
                    }
                },
                Some(done) = storage.join_next() => {
                    let (reply, archive) = done.map_err(|e| format!("a storage request: {e}"))?;
                    self.files.extend(archive);
                    write_frame(&mut stdin, &reply)
                        .await
                        .map_err(|e| format!("answering the job: {e}"))?;
                }
                _ = flush.tick() => self.flush().await,
                Ok(()) = self.control.changed() => {
                    let c = *self.control.borrow();
                    if c != Control::Run && kill_at.is_none() {
                        self.cancelled |= c == Control::Cancel;
                        self.abandoned |= c == Control::Abandon;
                        group.signal(Signal::TERM);
                        kill_at = Some(tokio::time::Instant::now() + grace);
                    }
                }
                () = kill => {
                    group.signal(Signal::KILL);
                    kill_at = None;
                }
            }
            // The server's reply to a batch can cancel the job too.
            if (self.cancelled || self.abandoned) && kill_at.is_none() && child.id().is_some() {
                group.signal(Signal::TERM);
                kill_at = Some(tokio::time::Instant::now() + grace);
            }
        }
    }

    /// Sends waiting events. A failure other than a stale lease leaves them
    /// to be sent again with the same sequence numbers.
    async fn flush(&mut self) {
        if self.events.is_empty() || self.abandoned {
            return;
        }
        let client = self.client.clone();
        let req = rp::PushJobEventsRequest {
            job_id: self.a.job_id.clone(),
            events: self.events.clone(),
            ..Default::default()
        };
        match client
            .push_job_events_with_options(
                req,
                CallOptions::default().with_timeout(Duration::from_secs(30)),
            )
            .await
        {
            Ok(r) => {
                let r = r.into_owned();
                self.events.retain(|e| e.seq > r.stored_seq);
                self.event_bytes = self.events.iter().map(|e| e.encoded_len() as usize).sum();
                if r.cancel && !self.cancelled {
                    eprintln!("hod-runner: {} was cancelled", job_name(&self.a));
                    self.cancelled = true;
                }
            }
            // A dead job token (the job ended, or went to another runner)
            // is refused as UNAUTHENTICATED: the lease is gone either way.
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::FailedPrecondition | ErrorCode::Unauthenticated
                ) =>
            {
                eprintln!(
                    "hod-runner: {}: {}; stopping it",
                    job_name(&self.a),
                    e.message.as_deref().unwrap_or("the lease is gone")
                );
                self.abandoned = true;
            }
            Err(e) => eprintln!("hod-runner: sending events: {e}; will retry"),
        }
    }

    /// Sends every waiting event, retrying for a while.
    async fn flush_all(&mut self) {
        let deadline = tokio::time::Instant::now() + RETRY_FOR;
        while !self.events.is_empty() && !self.abandoned {
            self.flush().await;
            if self.events.is_empty() || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Completes the job.
    async fn complete(
        &mut self,
        outcome: impl Into<EnumValue<rp::JobOutcome>>,
        reason: &str,
        last_seq: u64,
        outputs: impl IntoIterator<Item = (String, ir::OutputValue)>,
        guard: Option<ir::GuardReport>,
    ) {
        let req = rp::CompleteJobRequest {
            job_id: self.a.job_id.clone(),
            outcome: outcome.into(),
            reason: reason.into(),
            files: MessageField::some(rp::JobFiles {
                archives: self.files.clone(),
                ..Default::default()
            }),
            last_seq,
            outputs: outputs.into_iter().collect(),
            guard: guard.into(),
            ..Default::default()
        };
        let deadline = tokio::time::Instant::now() + RETRY_FOR;
        let mut wait = Duration::from_millis(500);
        loop {
            let client = self.client.clone();
            match client
                .complete_job_with_options(
                    req.clone(),
                    CallOptions::default().with_timeout(Duration::from_secs(60)),
                )
                .await
            {
                Ok(_) => return,
                Err(e)
                    if matches!(
                        e.code,
                        ErrorCode::FailedPrecondition
                            | ErrorCode::InvalidArgument
                            | ErrorCode::Unauthenticated
                    ) =>
                {
                    eprintln!("hod-runner: completing {}: {e}", job_name(&self.a));
                    return;
                }
                Err(e) if tokio::time::Instant::now() < deadline => {
                    eprintln!(
                        "hod-runner: completing {}: {e}; will retry",
                        job_name(&self.a)
                    );
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(10));
                }
                Err(e) => {
                    eprintln!(
                        "hod-runner: giving up completing {}: {e}",
                        job_name(&self.a)
                    );
                    return;
                }
            }
        }
    }
}

/// What storage requests need from their job's task.
struct StorageCtx {
    shared: Arc<Shared>,
    /// The job's own server client (see [`Task`]).
    client: Arc<Client>,
    a: rp::JobAssignment,
    dir: PathBuf,
}

impl StorageCtx {
    /// Carries out one storage request from the job process. Returns the
    /// reply, and a file archive uploaded for `CompleteJob`.
    async fn handle(
        self: Arc<Self>,
        r: pipe::StorageRequest,
    ) -> (pipe::SupervisorMessage, Option<rp::Blob>) {
        let id = r.id;
        if let Some(storage_request::Request::Identity(i)) = &r.request {
            let result = match self.identity(i.step, &i.name).await {
                Ok(t) => storage_reply::Result::IdentityToken(Box::new(t)),
                Err(e) => storage_reply::Result::Error(Box::new(pipe_to_wire(e))),
            };
            let reply = pipe::SupervisorMessage {
                message: Some(supervisor_message::Message::Reply(Box::new(
                    pipe::StorageReply {
                        id,
                        result: Some(result),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            };
            return (reply, None);
        }
        let put = matches!(
            r.request,
            Some(
                storage_request::Request::PutFiles(_)
                    | storage_request::Request::CachePut(_)
                    | storage_request::Request::DepsPut(_)
            )
        );
        let mut archive = None;
        let result: Reply = match r.request {
            Some(storage_request::Request::GetFiles(g)) => self.get_files(&g.job, id).await,
            Some(storage_request::Request::PutFiles(p)) => {
                let staged = Path::new(&p.dir);
                let up = self
                    .pack_and_upload(staged, rp::BlobKind::BLOB_KIND_FILES, id)
                    .await;
                let _ = tokio::fs::remove_dir_all(staged).await;
                up.map(|blob| {
                    archive = Some(blob);
                    None
                })
            }
            Some(storage_request::Request::CacheGet(g)) => self.lookup(&g.key, "", id).await,
            Some(storage_request::Request::CachePut(p)) => {
                let staged = Path::new(&p.dir);
                let done = self.cache_put(&p.key, "", staged, id).await;
                let _ = tokio::fs::remove_dir_all(staged).await;
                done.map(|()| None)
            }
            Some(storage_request::Request::DepsGet(g)) => self.lookup(&g.key, &g.family, id).await,
            Some(storage_request::Request::DepsPut(p)) => {
                let staged = Path::new(&p.dir);
                let done = self.cache_put(&p.key, &p.family, staged, id).await;
                let _ = tokio::fs::remove_dir_all(staged).await;
                done.map(|()| None)
            }
            Some(storage_request::Request::Identity(_)) => unreachable!("answered above"),
            None => Err(StorageError::failed("empty storage request")),
        };
        let result = match result {
            Ok(_) if put => pipe::Stored::default().into(),
            Ok(Some((dir, exact))) => pipe::Found {
                dir: dir.to_string_lossy().into_owned(),
                exact,
                ..Default::default()
            }
            .into(),
            Ok(None) => pipe::NotFound::default().into(),
            Err(e) => storage_reply::Result::Error(Box::new(pipe_to_wire(e))),
        };
        let reply = pipe::SupervisorMessage {
            message: Some(supervisor_message::Message::Reply(Box::new(
                pipe::StorageReply {
                    id,
                    result: Some(result),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        (reply, archive)
    }

    /// Asks the server for step `step`'s OIDC token `name`, with the job
    /// token: the job process never holds a credential that can mint.
    async fn identity(&self, step: u32, name: &str) -> Result<pipe::IdentityToken, StorageError> {
        let req = rp::MintIdentityRequest {
            job_id: self.a.job_id.clone(),
            step,
            name: name.into(),
            ..Default::default()
        };
        let got = retrying(&STORAGE_RETRIES, || async {
            self.client
                .mint_identity(req.clone())
                .await
                .map(|r| r.into_owned())
                .map_err(|e| rpc_error("getting an OIDC token", &e))
        })
        .await?;
        Ok(pipe::IdentityToken {
            token: got.token,
            expires_in_ms: got.expires_in_ms,
            ..Default::default()
        })
    }

    /// Downloads and unpacks the files of `job`, one the job needs.
    async fn get_files(&self, job: &str, id: u64) -> Reply {
        let Some(files) = self
            .a
            .needs
            .iter()
            .find(|n| n.name == job)
            .and_then(|n| n.files.as_option())
            .filter(|o| !o.archives.is_empty())
        else {
            return Ok(None);
        };
        let dir = self.dir.join("inputs").join(hod_pipeline::path_name(job));
        for (i, blob) in files.archives.iter().enumerate() {
            let file = self.dir.join(format!("input-{id}-{i}.tar.gz"));
            let got = retrying(&STORAGE_RETRIES, || self.fetch(blob, &file, &dir)).await;
            let _ = tokio::fs::remove_file(&file).await;
            got.map_err(|e| e.context(format_args!("the files of {job}")))?;
        }
        Ok(Some((dir, true)))
    }

    /// Looks a cache key up on the server, and unpacks a hit: a step's, or
    /// with a `family`, a dependency cache's.
    async fn lookup(&self, key: &str, family: &str, id: u64) -> Reply {
        if self.a.cache.is_unset() {
            return Ok(None);
        }
        let req = rp::LookupCacheRequest {
            job_id: self.a.job_id.clone(),
            key: key.into(),
            kind: kind(family).into(),
            family: family.into(),
            ..Default::default()
        };
        let hit = retrying(&STORAGE_RETRIES, || async {
            self.client
                .lookup_cache(req.clone())
                .await
                .map(|r| r.into_owned())
                .map_err(|e| rpc_error("looking the cache up", &e))
        })
        .await?;
        let Some(hit) = hit.hit.as_option() else {
            return Ok(None);
        };
        let Some(entry) = hit.blob.as_option() else {
            return Err(StorageError::failed("a cache hit without a blob"));
        };
        let file = self.dir.join(format!("cache-{id}.tar.gz"));
        let dir = self.dir.join("cache").join(id.to_string());
        let got = retrying(&STORAGE_RETRIES, || self.fetch(entry, &file, &dir)).await;
        let _ = tokio::fs::remove_file(&file).await;
        got.map_err(|e| e.context(format_args!("the cache entry from {}", hit.scope)))?;
        Ok(Some((dir, hit.exact || family.is_empty())))
    }

    /// Stores a staged cache entry under its key: a step's, or with a
    /// `family`, a dependency cache's.
    async fn cache_put(
        &self,
        key: &str,
        family: &str,
        staged: &Path,
        id: u64,
    ) -> Result<(), StorageError> {
        if self.a.cache.is_unset() {
            return Ok(());
        }
        let blob = self
            .pack_and_upload(staged, rp::BlobKind::BLOB_KIND_CACHE, id)
            .await?;
        let req = rp::CommitCacheRequest {
            job_id: self.a.job_id.clone(),
            key: key.into(),
            blob: MessageField::some(blob),
            kind: kind(family).into(),
            family: family.into(),
            ..Default::default()
        };
        retrying(&STORAGE_RETRIES, || async {
            self.client
                .commit_cache(req.clone())
                .await
                .map(|_| ())
                .map_err(|e| rpc_error("storing the cache entry", &e))
        })
        .await
    }

    /// Downloads `blob` to `file`, checks it, and unpacks it into `dir`.
    async fn fetch(&self, blob: &rp::Blob, file: &Path, dir: &Path) -> Result<(), StorageError> {
        let sha256 = download(&self.shared.http, &blob.url, file).await?;
        if !blob.sha256.is_empty() && sha256 != blob.sha256 {
            return Err(StorageError::failed(format!(
                "the download's SHA-256 is {sha256}, not {}",
                blob.sha256
            )));
        }
        let (f, d) = (file.to_path_buf(), dir.to_path_buf());
        tokio::task::spawn_blocking(move || archive::unpack(&f, &d))
            .await
            .map_err(|e| StorageError::failed(e.to_string()))?
            .map_err(|e| StorageError::failed(format!("unpacking: {e}")))
    }

    /// Packs `staged` and uploads it as a blob of `kind`.
    async fn pack_and_upload(
        &self,
        staged: &Path,
        kind: rp::BlobKind,
        id: u64,
    ) -> Result<rp::Blob, StorageError> {
        let file = self.dir.join(format!("upload-{id}.tar.gz"));
        let (s, f) = (staged.to_path_buf(), file.clone());
        let packed = tokio::task::spawn_blocking(move || archive::pack(&s, &f))
            .await
            .map_err(|e| StorageError::failed(e.to_string()))?
            .map_err(|e| StorageError::failed(format!("packing: {e}")))?;
        let size = i64::try_from(packed.size).unwrap_or(i64::MAX);
        let req = rp::PrepareUploadRequest {
            job_id: self.a.job_id.clone(),
            kind: kind.into(),
            size,
            sha256: packed.sha256.clone(),
            ..Default::default()
        };
        // A new upload URL for each try: the last one may have expired.
        let up = retrying(&STORAGE_RETRIES, || async {
            let up = self
                .client
                .prepare_upload(req.clone())
                .await
                .map_err(|e| rpc_error("preparing the upload", &e))?
                .into_owned();
            upload(&self.shared.http, &up.url, &up.headers, &file, packed.size).await?;
            Ok(up.key)
        })
        .await;
        let _ = tokio::fs::remove_file(&file).await;
        Ok(rp::Blob {
            key: up?,
            size,
            sha256: packed.sha256,
            ..Default::default()
        })
    }
}

/// The job process's process group: the job process and every process it
/// started, unless one moved to a group of its own.
#[derive(Debug, Clone, Copy)]
struct Group(Option<i32>);

impl Group {
    /// Sends `signal` to every process in the group: SIGTERM asks the job
    /// to stop as Ctrl-C does, SIGKILL ends whatever is left. A group with
    /// no processes left is fine. Groups 0 and 1 are refused: kill(2) reads
    /// them as the supervisor's own group and as every process it may
    /// signal.
    ///
    /// The group's ID can't be reused while any process in it is alive.
    /// Where the job process was reaped first and nothing else was left,
    /// the ID is free until the SIGKILL that follows, microseconds later.
    /// Signalling first would cut short the job process's own clean-up
    /// after it sends its result.
    fn signal(self, signal: Signal) {
        if let Some(pgid) = self.0.filter(|&p| p > 1).and_then(Pid::from_raw) {
            let _ = rustix::process::kill_process_group(pgid, signal);
        }
    }
}

/// A step cache entry has no family; a dependency cache entry has one.
fn kind(family: &str) -> rp::CacheKind {
    if family.is_empty() {
        rp::CacheKind::CACHE_KIND_STEP
    } else {
        rp::CacheKind::CACHE_KIND_DEPENDENCY
    }
}

/// Downloads `url` to `to`; returns its SHA-256, in hex.
async fn download(http: &reqwest::Client, url: &str, to: &Path) -> Result<String, StorageError> {
    use sha2::Digest;
    let file_error = |e: std::io::Error| StorageError::failed(format!("{}: {e}", to.display()));
    let mut resp = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| http_error("downloading", &e))?;
    let mut file = tokio::fs::File::create(to).await.map_err(file_error)?;
    let mut hash = sha2::Sha256::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| http_error("downloading", &e))?
    {
        hash.update(&chunk);
        file.write_all(&chunk).await.map_err(file_error)?;
    }
    file.flush().await.map_err(file_error)?;
    Ok(hex::encode(hash.finalize()))
}

/// Uploads `from` (`size` bytes) to `url` with `headers`: the URL accepts
/// only the size and SHA-256 PrepareUpload was asked for.
async fn upload(
    http: &reqwest::Client,
    url: &str,
    headers: impl IntoIterator<Item = (&String, &String)>,
    from: &Path,
    size: u64,
) -> Result<(), StorageError> {
    let file = tokio::fs::File::open(from)
        .await
        .map_err(|e| StorageError::failed(format!("{}: {e}", from.display())))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
    let mut req = http.put(url).header(reqwest::header::CONTENT_LENGTH, size);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    req.body(body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| http_error("uploading", &e))?;
    Ok(())
}

/// How long to wait before each retry of a storage request that may pass
/// (a busy or unreachable server or blob store), as GitHub's and
/// Buildkite's artifact uploads do.
const STORAGE_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// Runs `op`, again after each of `waits` while it fails in a way that may
/// pass.
async fn retrying<T, F, Fut>(waits: &[Duration], mut op: F) -> Result<T, StorageError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, StorageError>>,
{
    let mut waits = waits.iter();
    loop {
        match op().await {
            Err(e) if e.kind == StorageErrorKind::Unavailable => match waits.next() {
                Some(wait) => {
                    eprintln!("hod-runner: {e}; will retry in {}s", wait.as_secs());
                    tokio::time::sleep(*wait).await;
                }
                None => return Err(e),
            },
            done => return done,
        }
    }
}

/// An HTTP failure, which may pass if there was no answer, or a 5xx or
/// 429 one.
fn http_error(what: &str, e: &reqwest::Error) -> StorageError {
    let may_pass = match e.status() {
        Some(s) => s.is_server_error() || s == reqwest::StatusCode::TOO_MANY_REQUESTS,
        None => !(e.is_builder() || e.is_redirect() || e.is_decode()),
    };
    let message = format!("{what}: {e}");
    if may_pass {
        StorageError::unavailable(message)
    } else {
        StorageError::failed(message)
    }
}

/// A failed call to the server, which may pass if the server was busy or
/// unreachable.
fn rpc_error(what: &str, e: &connectrpc::ConnectError) -> StorageError {
    let message = format!("{what}: {e}");
    match e.code {
        ErrorCode::Unavailable
        | ErrorCode::DeadlineExceeded
        | ErrorCode::ResourceExhausted
        | ErrorCode::Aborted => StorageError::unavailable(message),
        _ => StorageError::failed(message),
    }
}

async fn write_frame(w: &mut ChildStdin, m: &impl Message) -> std::io::Result<()> {
    use zeroize::Zeroize;
    let mut frame = encode_frame(m)?;
    let written = w.write_all(&frame).await;
    // JobStart carries secret values.
    frame.zeroize();
    written?;
    w.flush().await
}

/// Forwards the job process's messages until its stdout closes.
async fn read_messages(mut r: ChildStdout, tx: mpsc::Sender<Result<job_message::Message, String>>) {
    loop {
        let mut len = [0u8; 4];
        if r.read_exact(&mut len).await.is_err() {
            return;
        }
        let len = match check_len(len) {
            Ok(len) => len,
            Err(e) => {
                let _ = tx.send(Err(format!("job message: {e}"))).await;
                return;
            }
        };
        let mut buf = vec![0u8; len];
        if let Err(e) = r.read_exact(&mut buf).await {
            let _ = tx.send(Err(format!("reading the job: {e}"))).await;
            return;
        }
        let msg = match pipe::JobMessage::decode_from_slice(&buf) {
            Ok(m) => m.message,
            Err(e) => {
                let _ = tx.send(Err(format!("bad job message: {e}"))).await;
                return;
            }
        };
        if let Some(m) = msg
            && tx.send(Ok(m)).await.is_err()
        {
            return;
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn storage_retries_only_what_may_pass() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let mock =
            |p: &str, status: u16| Mock::given(path(p)).respond_with(ResponseTemplate::new(status));
        mock("/busy", 503).expect(3).mount(&server).await;
        mock("/gone", 404).expect(1).mount(&server).await;
        mock("/flaky", 503).up_to_n_times(2).mount(&server).await;
        Mock::given(path("/flaky"))
            .respond_with(ResponseTemplate::new(200).set_body_string("hi"))
            .mount(&server)
            .await;
        let http = hod_tls::client();
        let file = std::env::temp_dir().join(format!("hod-retry-{}", std::process::id()));
        let get = |url: String| {
            let (http, file) = (&http, &file);
            retrying(&[Duration::ZERO; 2], move || {
                let url = url.clone();
                async move { download(http, &url, file).await }
            })
        };

        let busy = get(format!("{}/busy", server.uri())).await.unwrap_err();
        assert_eq!(busy.kind, StorageErrorKind::Unavailable, "{busy}");
        let gone = get(format!("{}/gone", server.uri())).await.unwrap_err();
        assert_eq!(gone.kind, StorageErrorKind::Failed, "{gone}");
        let flaky = get(format!("{}/flaky", server.uri())).await.unwrap();
        assert_eq!(
            flaky,
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"hi"))
        );
        // Nothing listens on port 1.
        let refused = get("http://127.0.0.1:1/x".into()).await.unwrap_err();
        assert_eq!(refused.kind, StorageErrorKind::Unavailable, "{refused}");
        let _ = std::fs::remove_file(&file);
        server.verify().await;
    }

    /// Whether process `pid` is still running: it exists and, where /proc
    /// tells, isn't a zombie waiting to be reaped.
    fn alive(pid: i32) -> bool {
        let Some(p) = Some(pid).filter(|&p| p > 0).and_then(Pid::from_raw) else {
            return false;
        };
        if rustix::process::test_kill_process(p).is_err() {
            return false;
        }
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            // The state follows the command name, which is in parentheses.
            Ok(stat) => stat
                .rsplit_once(") ")
                .is_none_or(|(_, rest)| !rest.starts_with('Z')),
            Err(_) => true,
        }
    }

    #[tokio::test]
    async fn stopping_a_job_reaches_the_processes_it_started() {
        // A shell that starts a grandchild and waits for it, as a host step
        // does; it prints the grandchild's PID.
        let mut child = Command::new("sh")
            .args(["-c", "sleep 300 & echo $!; wait"])
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = Group(child.id().and_then(|p| i32::try_from(p).ok()));
        let mut out = child.stdout.take().unwrap();
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while out.read_exact(&mut b).await.is_ok() && b[0] != b'\n' {
            line.push(b[0]);
        }
        let grandchild: i32 = String::from_utf8(line).unwrap().trim().parse().unwrap();
        assert!(alive(grandchild));

        group.signal(Signal::TERM);
        child.wait().await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive(grandchild) {
            assert!(
                std::time::Instant::now() < deadline,
                "the grandchild survived"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
