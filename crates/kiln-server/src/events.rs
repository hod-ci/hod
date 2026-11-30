//! `GET /orgs/{org}/events`: changes to runs and jobs as Server-Sent
//! Events that hint at them (ui.md, section 4). An event carries a row's
//! new version and the fields a list shows; clients fetch anything else,
//! drop hints older than what they hold, and refetch after `resync` or a
//! reconnect. Nothing is replayed.
//!
//! The database announces each changed run on `kiln_runs` (a trigger), and
//! every server's `listen()` hands it to [`EventHub::changed`]. Announcements
//! of one run are gathered for [`GATHER`], then one read of the run and its
//! jobs is compared with the versions this server already sent, and only
//! rows whose version grew go out, on the org's broadcast. Each stream
//! filters it by its project or run.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use kiln_api::{Chain, HELLO_EVENT, Hello, JOB_EVENT, JobHint, RESYNC_EVENT, RUN_EVENT, RunHint};
use kiln_store::OrgId;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::App;

/// How long announcements of one run are gathered before it is read.
pub const GATHER: Duration = Duration::from_millis(250);
/// How often an idle stream sends a comment, so proxies keep it open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// Changes an org's broadcast holds for its slowest stream; one further
/// behind gets `resync`.
const BACKLOG: usize = 1024;
/// Runs whose sent versions are remembered before idle ones are forgotten.
/// A forgotten run's next change sends all its rows again: harmless.
const REMEMBERED: usize = 4096;
/// How long a run's sent versions are kept after its last change, once
/// there are more than [`REMEMBERED`].
const IDLE: Duration = Duration::from_secs(300);

/// One change, for the streams of its org.
#[derive(Debug, Clone)]
pub enum Change {
    /// A run or a job of it changed.
    Row {
        /// The run's project, for streams of one project.
        project: String,
        /// The run, for streams of one run.
        run: Uuid,
        /// What changed.
        hint: Hint,
    },
    /// Changes may have been missed: refetch.
    Resync,
}

/// A run's or a job's new state.
#[derive(Debug, Clone)]
pub enum Hint {
    /// The run's.
    Run(RunHint),
    /// One of its jobs'.
    Job(JobHint),
}

/// Versions already sent of one run and its jobs.
struct Sent {
    run: i64,
    jobs: HashMap<Uuid, i64>,
    at: Instant,
}

/// The server's event streams, by org.
#[derive(Default)]
pub struct EventHub {
    orgs: Mutex<HashMap<OrgId, broadcast::Sender<Arc<Change>>>>,
    /// Runs announced and waiting to be read.
    gathering: Mutex<HashSet<(OrgId, Uuid)>>,
    sent: Mutex<HashMap<Uuid, Sent>>,
}

impl EventHub {
    /// A new stream's view of `org`'s changes.
    pub fn subscribe(&self, org: OrgId) -> broadcast::Receiver<Arc<Change>> {
        let mut orgs = lock(&self.orgs);
        orgs.entry(org)
            .or_insert_with(|| broadcast::channel(BACKLOG).0)
            .subscribe()
    }

    /// The sender of `org`'s changes, if a stream of it is open here.
    fn sender(&self, org: OrgId) -> Option<broadcast::Sender<Arc<Change>>> {
        let mut orgs = lock(&self.orgs);
        let tx = orgs.get(&org)?;
        if tx.receiver_count() == 0 {
            orgs.remove(&org);
            return None;
        }
        Some(tx.clone())
    }

    /// The database announced a change to `run`: reads it after [`GATHER`],
    /// unless that is already planned or no stream of its org is open here.
    pub fn changed(app: &Arc<App>, org: OrgId, run: Uuid) {
        let hub = &app.events;
        if hub.sender(org).is_none() || !lock(&hub.gathering).insert((org, run)) {
            return;
        }
        let app = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(GATHER).await;
            lock(&app.events.gathering).remove(&(org, run));
            if let Err(e) = app.events.send(&app, org, run).await {
                tracing::warn!(%run, error = %Chain(&e), "reading a changed run");
                app.events.resync(Some(org));
            }
        });
    }

    /// Sends `run`'s rows whose versions grew since they were last sent.
    async fn send(&self, app: &App, org: OrgId, run: Uuid) -> Result<(), kiln_store::Error> {
        let Some(tx) = self.sender(org) else {
            return Ok(());
        };
        let Some((r, jobs)) = app.store.get_run(org, run).await? else {
            return Ok(());
        };
        let mut out = Vec::new();
        {
            let mut sent = lock(&self.sent);
            if sent.len() >= REMEMBERED {
                sent.retain(|_, s| s.at.elapsed() < IDLE);
                // Still full: forget the least recently changed half.
                if sent.len() >= REMEMBERED {
                    let mut ats: Vec<Instant> = sent.values().map(|s| s.at).collect();
                    ats.sort_unstable();
                    let cut = ats[ats.len() / 2];
                    sent.retain(|_, s| s.at > cut);
                }
            }
            let s = sent.entry(run).or_insert_with(|| Sent {
                run: -1,
                jobs: HashMap::new(),
                at: Instant::now(),
            });
            s.at = Instant::now();
            if r.version > s.run {
                s.run = r.version;
                out.push(Hint::Run(RunHint {
                    id: r.id.to_string(),
                    project: r.project.clone(),
                    number: r.number,
                    version: r.version,
                    status: r.status,
                    result: r.result,
                    attempt: r.attempt,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                }));
            }
            for j in jobs {
                let v = s.jobs.entry(j.id).or_insert(-1);
                if j.version > *v {
                    *v = j.version;
                    out.push(Hint::Job(JobHint {
                        id: j.id.to_string(),
                        run: run.to_string(),
                        name: j.name,
                        version: j.version,
                        status: j.status,
                        result: j.result,
                        attempt: j.attempt,
                        started_at: j.started_at,
                        finished_at: j.finished_at,
                    }));
                }
            }
            // Sent while `sent` is held, so two reads of one run racing
            // each other can't put a newer version on the broadcast before
            // an older one. Sending to a broadcast doesn't block.
            for hint in out {
                // No receiver left: nothing to do.
                let _ = tx.send(Arc::new(Change::Row {
                    project: r.project.clone(),
                    run,
                    hint,
                }));
            }
        }
        Ok(())
    }

    /// Sends `change` to `org`'s streams open here.
    pub fn publish(&self, org: OrgId, change: Change) {
        if let Some(tx) = self.sender(org) {
            let _ = tx.send(Arc::new(change));
        }
    }

    /// Tells `org`'s streams (every org's with `None`) that they may have
    /// missed changes, as when the database's announcements were lost.
    pub fn resync(&self, org: Option<OrgId>) {
        let orgs = lock(&self.orgs);
        for (o, tx) in orgs.iter() {
            if org.is_none_or(|org| org == *o) {
                let _ = tx.send(Arc::new(Change::Resync));
            }
        }
        // What was sent before may have been missed too.
        if org.is_none() {
            lock(&self.sent).clear();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Which of an org's changes a stream wants.
#[derive(Debug, Clone)]
pub enum Topic {
    /// All of them.
    Org,
    /// The runs of these projects, by name: an org's changes for a caller
    /// who may read only some of its projects (docs/design/auth.md).
    Projects(std::collections::HashSet<String>),
    /// One project's runs.
    Project(String),
    /// One run and its jobs.
    Run(Uuid),
}

impl Topic {
    fn wants(&self, project: &str, run: Uuid) -> bool {
        match self {
            Topic::Org => true,
            Topic::Projects(ps) => ps.contains(project),
            Topic::Project(p) => p == project,
            Topic::Run(r) => *r == run,
        }
    }
}

/// The stream of `org`'s changes that `topic` wants, until `ended` is
/// cancelled ([`crate::stream_gate`]).
pub fn stream(
    app: Arc<App>,
    org: OrgId,
    topic: Topic,
    ended: crate::stream_gate::StreamEnd,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, mut rx) = mpsc::channel(16);
    // Subscribed before `hello`, so a client that refetches after it
    // misses nothing.
    let changes = app.events.subscribe(org);
    tokio::spawn(async move {
        if let Err(e) = follow(&app, changes, &topic, &tx, &ended).await {
            tracing::warn!(error = %Chain(&e), "streaming events");
        }
    });
    let events = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok)));
    Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

async fn follow(
    app: &App,
    mut changes: broadcast::Receiver<Arc<Change>>,
    topic: &Topic,
    tx: &mpsc::Sender<Event>,
    ended: &CancellationToken,
) -> Result<(), axum::Error> {
    let now = app.store.clock().now();
    if !emit(
        ended,
        tx,
        Event::default()
            .event(HELLO_EVENT)
            .json_data(Hello { server_time: now })?,
    )
    .await
    {
        return Ok(());
    }
    loop {
        let change = tokio::select! {
            c = changes.recv() => c,
            () = tx.closed() => return Ok(()),
            () = ended.cancelled() => return Ok(()),
        };
        let event = match change {
            Ok(c) => match &*c {
                Change::Row { project, run, hint } if topic.wants(project, *run) => match hint {
                    Hint::Run(h) => Event::default().event(RUN_EVENT).json_data(h)?,
                    Hint::Job(h) => Event::default().event(JOB_EVENT).json_data(h)?,
                },
                Change::Row { .. } => continue,
                Change::Resync => resync()?,
            },
            Err(broadcast::error::RecvError::Lagged(_)) => resync()?,
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        };
        if !emit(ended, tx, event).await {
            return Ok(());
        }
    }
}

fn resync() -> Result<Event, axum::Error> {
    Event::default()
        .event(RESYNC_EVENT)
        .json_data(serde_json::json!({}))
}

/// Sends `event`; false once the client has gone or the stream ended.
async fn emit(ended: &CancellationToken, tx: &mpsc::Sender<Event>, event: Event) -> bool {
    // Nothing more once the stream has ended, even with room to send it.
    tokio::select! {
        biased;
        () = ended.cancelled() => false,
        sent = tx.send(event) => sent.is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_pick_their_changes() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        assert!(Topic::Org.wants("app", a));
        let only_app = Topic::Projects(["app".to_string()].into());
        assert!(only_app.wants("app", a));
        assert!(!only_app.wants("web", a));
        assert!(Topic::Project("app".into()).wants("app", a));
        assert!(!Topic::Project("web".into()).wants("app", a));
        assert!(Topic::Run(a).wants("app", a));
        assert!(!Topic::Run(b).wants("app", a));
    }
}
