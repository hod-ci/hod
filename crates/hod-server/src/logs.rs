//! Job logs (walking-skeleton.md, phase 8). A running attempt's log is in
//! Postgres (`log_chunks`, hod_store::logs), written as `PushJobEvents`
//! batches arrive, so it survives a server restart; when the attempt ends,
//! [`archive`] joins it into one blob. This module is the in-memory part:
//! live chunks handed to this server's viewers, and step names.
//!
//! Viewers whose job's runner talks to another server don't get its chunks
//! here; they read the table (the log stream checks it every second).
//! Batched wake-ups across servers come in milestone 4.

use hod_api::Chain;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hod_store::OrgId;
use hod_store::logs::{Chunk, LOG_ARCHIVE_LOCK};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::App;
use crate::blobs::Blobs;

/// Live chunks a viewer can fall behind by before it reads the table
/// instead.
const LIVE_CHUNKS: usize = 64;
/// How long after an attempt ends the sweeper takes over its archiving
/// from the server that ended it.
const ARCHIVE_GRACE: Duration = Duration::from_secs(60);
/// How often the sweeper looks.
const ARCHIVE_EVERY: Duration = Duration::from_secs(30);

/// An attempt: a job ID and its attempt number.
type Key = (Uuid, i32);

/// One log of an attempt: the job's (`None`), or a service's.
type LogKey = (Uuid, i32, Option<String>);

/// Live chunks and step names of running attempts, and the terminal models
/// of the logs this server stores.
#[derive(Default)]
pub struct LogHub {
    live: Mutex<HashMap<LogKey, broadcast::Sender<Arc<Chunk>>>>,
    steps: Mutex<HashMap<Key, Arc<Vec<String>>>>,
    /// The logs' models, so a batch's rows needn't restore one.
    pub models: hod_store::rows::Models,
}

/// Rows in each segment of an archived log's rows blob: a read of any row
/// decompresses at most this many.
const SEGMENT_ROWS: usize = 4096;

/// The blob key of an attempt's complete log, or of its service's.
pub fn blob_key(
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
) -> Result<String, crate::Error> {
    log_key(org, job, attempt, service, "log")
}

/// The blob key of an attempt's log's rows (logs.md, section 6), or of its
/// service's.
pub fn rows_key(
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
) -> Result<String, crate::Error> {
    log_key(org, job, attempt, service, "rows")
}

/// The blob key of an attempt's `ext` file, or of its service's.
fn log_key(
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
    ext: &str,
) -> Result<String, crate::Error> {
    match service {
        None => Blobs::key(org, &format!("logs/{job}/{attempt}.{ext}")),
        Some(name) => Blobs::key(org, &format!("logs/{job}/{attempt}/services/{name}.{ext}")),
    }
}

impl LogHub {
    /// Live chunks of `job`'s `attempt`'s log (or its `service`'s) stored
    /// from now on. The channel closes when the attempt's logs are archived
    /// here.
    pub fn subscribe(
        &self,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
    ) -> broadcast::Receiver<Arc<Chunk>> {
        crate::lock(&self.live)
            .entry((job, attempt, service.map(String::from)))
            .or_insert_with(|| broadcast::channel(LIVE_CHUNKS).0)
            .subscribe()
    }

    /// Hands a stored chunk to the attempt's viewers, if it has any.
    pub fn publish(&self, job: Uuid, attempt: i32, service: Option<&str>, chunk: Chunk) {
        let mut live = crate::lock(&self.live);
        let key = (job, attempt, service.map(String::from));
        if let Some(tx) = live.get(&key) {
            if tx.receiver_count() == 0 {
                live.remove(&key);
            } else {
                let _ = tx.send(Arc::new(chunk));
            }
        }
    }

    /// Forgets a viewer's channel once nobody else follows the attempt.
    pub fn unsubscribe(&self, job: Uuid, attempt: i32, service: Option<&str>) {
        let mut live = crate::lock(&self.live);
        let key = (job, attempt, service.map(String::from));
        if live.get(&key).is_some_and(|tx| tx.receiver_count() == 0) {
            live.remove(&key);
        }
    }

    /// The attempt has ended and its log is archived: viewers' channels
    /// close, and its step names are forgotten.
    pub fn end(&self, job: Uuid, attempt: i32) {
        crate::lock(&self.live).retain(|(j, a, _), _| (*j, *a) != (job, attempt));
        crate::lock(&self.steps).remove(&(job, attempt));
        self.models.forget(job, attempt);
    }

    /// The attempt's step names, by index, if known here.
    pub fn steps(&self, job: Uuid, attempt: i32) -> Option<Arc<Vec<String>>> {
        crate::lock(&self.steps).get(&(job, attempt)).cloned()
    }

    /// Remembers the attempt's step names, from its pipeline.
    pub fn set_steps(&self, job: Uuid, attempt: i32, names: Vec<String>) -> Arc<Vec<String>> {
        let names = Arc::new(names);
        crate::lock(&self.steps).insert((job, attempt), names.clone());
        names
    }
}

/// Writes an ended attempt's log from `log_chunks` to blob storage, where
/// readers look for it from then on, and deletes the chunks. If the write
/// fails, the chunks stay, and [`archive`] tries again. An empty log gets
/// no blob.
pub async fn store_log(app: &App, org: OrgId, job: Uuid, attempt: i32) -> Result<(), crate::Error> {
    let Some(state) = app.store.log_state(org, job, attempt).await? else {
        return Ok(());
    };
    if !state.stored {
        // Rows first: a model that fell behind catches up from the chunks.
        archive_rows(app, org, job, attempt, None, None).await?;
        // The attempt has ended: its services don't change any more.
        let services = app.store.job_services(org, job, attempt).await?;
        for s in &services {
            archive_rows(app, org, job, attempt, Some(&s.name), None).await?;
        }
        let log = app.store.read_log(org, job, attempt, 0).await?;
        if !log.is_empty() {
            app.blobs
                .put(&blob_key(org, job, attempt, None)?, log)
                .await?;
        }
        for s in &services {
            let log = app
                .store
                .read_service_log(org, job, attempt, &s.name, 0)
                .await?;
            if !log.is_empty() {
                app.blobs
                    .put(&blob_key(org, job, attempt, Some(&s.name))?, log)
                    .await?;
            }
        }
        app.store.mark_log_stored(org, job, attempt).await?;
    }
    app.logs.end(job, attempt);
    Ok(())
}

/// Finishes an ended attempt's log's rows (`service`'s, or the job's) and
/// moves them into its rows blob, in segments of [`SEGMENT_ROWS`]. `raw`
/// is the whole log, for one whose chunks are gone. Safe to repeat: a
/// finished log isn't finished again, and segments already in the blob
/// aren't moved again.
pub async fn archive_rows(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
    raw: Option<&[u8]>,
) -> Result<(), crate::Error> {
    use hod_store::rows::{Segment, decode, encode};
    app.store
        .finish_rows(org, job, attempt, service, raw, &app.logs.models)
        .await?;
    let inline: Vec<Segment> = app
        .store
        .log_segments(org, job, attempt, service, 1, u64::MAX >> 1)
        .await?
        .into_iter()
        .filter(|s| s.data.is_some())
        .collect();
    if inline.is_empty() {
        return Ok(());
    }
    let (mut blob, mut segments, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    let mut flush = |rows: &mut Vec<hod_api::LogRow>| -> Result<(), crate::Error> {
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Ok(());
        };
        let marked = |level| {
            let n = rows
                .iter()
                .filter(|r| r.mark.as_ref().is_some_and(|m| m.level == level))
                .count();
            u32::try_from(n).unwrap_or(u32::MAX)
        };
        let data = encode(rows)?;
        segments.push(Segment {
            first_n: first.n,
            count: u32::try_from(rows.len()).unwrap_or(u32::MAX),
            first_ts: rows.iter().map(|r| r.ts).min().unwrap_or(first.ts),
            last_ts: rows.iter().map(|r| r.ts).max().unwrap_or(last.ts),
            errors: marked(hod_api::MarkLevel::Error),
            warnings: marked(hod_api::MarkLevel::Warning),
            data: None,
            blob: Some((blob.len() as u64, data.len() as u64)),
        });
        blob.extend_from_slice(&data);
        rows.clear();
        Ok(())
    };
    for s in &inline {
        for r in decode(s.data.as_deref().unwrap_or_default())? {
            rows.push(r);
            if rows.len() == SEGMENT_ROWS {
                flush(&mut rows)?;
            }
        }
    }
    flush(&mut rows)?;
    app.blobs
        .put(&rows_key(org, job, attempt, service)?, blob)
        .await?;
    app.store
        .move_segments_to_blob(org, job, attempt, service, &segments)
        .await?;
    Ok(())
}

/// Makes sure an ended attempt's log (`service`'s, or the job's) has its
/// rows: a log archived before rows existed gets them now, built once from
/// its raw blob, and stored like any other.
pub async fn ensure_rows(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
) -> Result<(), crate::Error> {
    if app
        .store
        .log_model(org, job, attempt, service)
        .await?
        .is_some_and(|m| m.finished || m.other_version)
    {
        return Ok(());
    }
    let Some(state) = app.store.log_state(org, job, attempt).await? else {
        return Ok(());
    };
    if !state.stored {
        // Still in the chunk table: the archiver finishes its rows.
        return Ok(());
    }
    let raw = app
        .blobs
        .read(&blob_key(org, job, attempt, service)?)
        .await?
        .unwrap_or_default();
    archive_rows(app, org, job, attempt, service, Some(&raw)).await
}

/// Archives the logs of attempts that ended a while ago but are still in
/// `log_chunks`: the server that ended them stopped, or its blob write
/// failed. One server sweeps at a time.
pub async fn archive(app: Arc<App>) {
    let mut tick = tokio::time::interval(ARCHIVE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let lock = match app.store.try_advisory_lock(LOG_ARCHIVE_LOCK).await {
            Ok(Some(lock)) => lock,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(error = %Chain(&e), "log archiver");
                continue;
            }
        };
        if let Err(e) = archive_once(&app, ARCHIVE_GRACE).await {
            tracing::warn!(error = %Chain(&*e), "log archiver");
        }
        if let Err(e) = lock.release().await {
            tracing::warn!(error = %Chain(&e), "log archiver");
        }
    }
}

/// One sweep of [`archive`], without the lock: archives attempts that
/// ended more than `grace` ago. Returns how many it archived.
pub async fn archive_once(app: &App, grace: Duration) -> Result<usize, crate::Error> {
    let mut n = 0;
    for (org, job, attempt) in app.store.unarchived_logs(grace, 100).await? {
        store_log(app, org, job, attempt).await?;
        n += 1;
    }
    if n > 0 {
        tracing::info!(logs = n, "archived logs left behind");
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn viewers_get_live_chunks_until_the_attempt_ends() {
        let hub = LogHub::default();
        let job = Uuid::now_v7();
        // Nobody follows: nothing is kept.
        hub.publish(
            job,
            1,
            None,
            Chunk {
                offset: 0,
                data: b"lost".to_vec(),
            },
        );
        let mut rx = hub.subscribe(job, 1, None);
        let mut other = hub.subscribe(job, 2, None);
        let mut service = hub.subscribe(job, 1, Some("db"));
        hub.publish(
            job,
            1,
            None,
            Chunk {
                offset: 4,
                data: b"seen".to_vec(),
            },
        );
        hub.publish(
            job,
            1,
            Some("db"),
            Chunk {
                offset: 0,
                data: b"db up".to_vec(),
            },
        );
        assert_eq!(rx.recv().await.unwrap().data, b"seen");
        assert_eq!(service.recv().await.unwrap().data, b"db up");
        assert!(other.try_recv().is_err(), "another attempt's chunk");
        assert!(rx.try_recv().is_err(), "a service's chunk");
        hub.end(job, 1);
        assert!(matches!(
            rx.recv().await,
            Err(broadcast::error::RecvError::Closed)
        ));
        assert!(matches!(
            service.recv().await,
            Err(broadcast::error::RecvError::Closed)
        ));

        drop(other);
        hub.unsubscribe(job, 2, None);
        assert!(crate::lock(&hub.live).is_empty());

        assert!(hub.steps(job, 1).is_none());
        hub.set_steps(job, 1, vec!["build".into()]);
        assert_eq!(hub.steps(job, 1).unwrap()[0], "build");
        hub.end(job, 1);
        assert!(hub.steps(job, 1).is_none());
    }
}
