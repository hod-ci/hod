//! Job logs while their attempts run (walking-skeleton.md, phase 8): each
//! batch of runner events is one transaction that appends its log bytes to
//! `log_chunks` and records the last event stored, so a server restart
//! loses nothing the runner was told is stored. When the attempt ends, the
//! server joins its chunks into one blob and calls [`Store::mark_log_stored`].
//!
//! A job has one log: the setup log, then each step's output, as one byte
//! stream (runner-protocol.md, section 6). Runners send it in chunks with
//! their offset in that stream; a chunk overlapping what is stored adds
//! only its new bytes.

use std::time::Duration;

use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use std::ops::Range;

use crate::rows::{self, Models, Piece, RowBatch};
use crate::runners::interval;
use crate::{OrgId, Result, Store, from_db, to_db};

/// The advisory lock of the log archiver's sweep, so one server runs it.
pub const LOG_ARCHIVE_LOCK: i64 = 0x686f_645f_6c6f_6773; // "hod_logs"

/// The default limit of an attempt's log: past it the job is stopped with
/// `log_limit` and the rest of its output is dropped, so a runaway job
/// can't fill the database (logs.md, section 7).
pub const DEFAULT_LOG_LIMIT: u64 = 100 << 20;

/// What a log cut off at `limit` bytes ends with.
fn limit_notice(limit: u64) -> Vec<u8> {
    format!(
        "\nhod: the log passed the limit of {} MiB: the job is stopped, and the rest of its output was dropped\n",
        limit >> 20
    )
    .into_bytes()
}
/// A service's log is cut off at this size.
pub const MAX_SERVICE_LOG: u64 = 16 << 20;
/// What a cut-off service log ends with.
pub const SERVICE_TRUNCATED: &[u8] =
    b"\nhod: the service's log is longer than 16 MiB; the rest was dropped\n";

/// One runner event of a batch.
#[derive(Debug, Clone)]
pub enum Event<'a> {
    /// Log bytes at `offset` in the runner's log stream of a service.
    ServiceLog {
        /// The service's name.
        service: &'a str,
        /// Where they start in the runner's stream of the service's log.
        offset: u64,
        /// The bytes, ANSI codes kept.
        data: &'a [u8],
        /// When the runner read them.
        at: OffsetDateTime,
    },
    /// A service started and is ready.
    ServiceReady {
        /// The service's name.
        service: &'a str,
        /// Its image.
        image: &'a str,
        /// When.
        at: OffsetDateTime,
    },
    /// A service stopped while the job ran.
    ServiceExited {
        /// The service's name.
        service: &'a str,
        /// Its exit code.
        code: i32,
        /// When.
        at: OffsetDateTime,
    },
    /// Log bytes at `offset` in the runner's log stream.
    Log {
        /// Where they start in the runner's stream.
        offset: u64,
        /// The bytes, ANSI codes kept.
        data: &'a [u8],
        /// When the runner read them.
        at: OffsetDateTime,
        /// The step whose output they are; `None` for the setup.
        step: Option<u32>,
        /// A message from Hod itself, not a program's output.
        hod: bool,
    },
    /// Step `idx` started.
    StepStarted {
        /// The step's index in the job.
        idx: i32,
        /// Its display name.
        name: &'a str,
        /// When it started.
        at: OffsetDateTime,
    },
    /// Step `idx` ended. A step that ended without starting (skipped) gets
    /// its row here.
    StepFinished {
        /// The step's index in the job.
        idx: i32,
        /// Its display name.
        name: &'a str,
        /// `success`, `failure`, `skipped`, `cached`, `cancelled` or
        /// `timed_out`.
        outcome: &'a str,
        /// Its failure is allowed (`allow_failure:`).
        allowed: bool,
        /// The script's exit code, if it ran.
        exit_code: Option<i32>,
        /// Why it was skipped or failed.
        reason: &'a str,
        /// How long it took.
        duration_ms: i64,
    },
}

impl Event<'_> {
    /// Whether it changes what is shown with its job (steps, services), as
    /// log bytes don't.
    fn shown_with_job(&self) -> bool {
        !matches!(self, Event::Log { .. } | Event::ServiceLog { .. })
    }
}

/// Bytes appended to an attempt's stored log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Where they start in the stored log.
    pub offset: u64,
    /// The bytes.
    pub data: Vec<u8>,
}

/// What [`Store::store_events`] did.
#[derive(Debug)]
pub struct Stored {
    /// The last event sequence number stored, this batch's or earlier.
    pub events_seq: u64,
    /// The batch's new log bytes, if any.
    pub appended: Option<Chunk>,
    /// The batch's new bytes of services' logs, by service.
    pub services_appended: Vec<(String, Chunk)>,
    /// The rows the batch made, for each log it added to.
    pub rows: Vec<RowBatch>,
    /// The job's log is past its limit (this batch took it there, or an
    /// earlier one did): the job must stop.
    pub over_limit: bool,
}

/// A job attempt's service, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Its name.
    pub name: String,
    /// Its image; empty until it was ready.
    pub image: String,
    /// `starting`, `ready` or `exited`.
    pub status: String,
    /// Its exit code, once it exited.
    pub exit_code: Option<i32>,
    /// When it was ready.
    pub ready_at: Option<OffsetDateTime>,
    /// When it exited.
    pub exited_at: Option<OffsetDateTime>,
}

/// Where an attempt's log is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogState {
    /// The last runner event stored.
    pub events_seq: u64,
    /// Bytes stored.
    pub len: u64,
    /// The attempt has ended.
    pub ended: bool,
    /// The log is in blob storage, no longer in `log_chunks`.
    pub stored: bool,
}

/// An attempt's log being built: where the runner's stream and the stored
/// log are.
struct Building {
    received: u64,
    len: u64,
    data: Vec<u8>,
    /// Where it is cut off, and what it then ends with.
    max: u64,
    truncated: Vec<u8>,
    /// This batch cut it off.
    crossed: bool,
}

/// Where [`Building::append`] put a chunk's bytes in `data`: the program's,
/// and Hod's notice if the chunk took the log past its limit.
#[derive(Debug, Default, PartialEq, Eq)]
struct Appended {
    body: Range<usize>,
    notice: Option<Range<usize>>,
}

impl Building {
    /// Adds a chunk at `offset` in the runner's stream: only its bytes past
    /// what was received, cut off at `max`.
    fn append(&mut self, offset: u64, chunk: &[u8]) -> Appended {
        let new = if offset <= self.received {
            let skip = usize::try_from(self.received - offset).unwrap_or(usize::MAX);
            chunk.get(skip..).unwrap_or_default()
        } else {
            // A gap: bytes before it never arrived. Keep what does rather
            // than nothing.
            chunk
        };
        self.received = self.received.max(offset) + new.len() as u64;
        let stored = self.len + self.data.len() as u64;
        let start = self.data.len();
        if stored >= self.max {
            return Appended {
                body: start..start,
                notice: None,
            };
        }
        let room = usize::try_from(self.max - stored).unwrap_or(usize::MAX);
        if new.len() < room {
            self.data.extend_from_slice(new);
            Appended {
                body: start..self.data.len(),
                notice: None,
            }
        } else {
            self.data.extend_from_slice(&new[..room]);
            let body = start..self.data.len();
            self.data.extend_from_slice(&self.truncated);
            self.crossed = true;
            Appended {
                body,
                notice: Some(notice_range(&self.data, self.truncated.len())),
            }
        }
    }

    /// The bytes added since the last flush, as a chunk at the stored
    /// log's end, or `None` if there are none. They count as stored after:
    /// `len` moves to [`Building::end`], which stays where it was.
    fn take_chunk(&mut self) -> Option<Chunk> {
        let data = std::mem::take(&mut self.data);
        (!data.is_empty()).then(|| {
            let offset = self.len;
            self.len += data.len() as u64;
            Chunk { offset, data }
        })
    }

    /// The stored log's length so far.
    fn end(&self) -> u64 {
        self.len + self.data.len() as u64
    }

    /// Notes where a chunk's bytes went, for the rows.
    fn pieces(a: Appended, at: OffsetDateTime, step: Option<u32>, hod: bool, to: &mut Vec<Piece>) {
        if !a.body.is_empty() {
            to.push(Piece {
                range: a.body,
                at,
                step,
                hod,
            });
        }
        if let Some(notice) = a.notice {
            to.push(Piece {
                range: notice,
                at,
                step,
                hod: true,
            });
        }
    }
}

/// The notice at the end of `data`, `len` bytes, but its leading newline:
/// that ends the program's line in the raw log, which the model does by
/// itself for a message from Hod.
fn notice_range(data: &[u8], len: usize) -> Range<usize> {
    (data.len() - len + 1).min(data.len())..data.len()
}

/// A log from `offset`, joined from its stored chunks (`offset`, bytes) in
/// order: the ones that end past `offset`, the first cut to start there.
fn join_from(offset: u64, chunks: impl IntoIterator<Item = (i64, Vec<u8>)>) -> Vec<u8> {
    let mut out = Vec::new();
    for (start, data) in chunks {
        let skip = usize::try_from(offset.saturating_sub(from_db(start))).unwrap_or(usize::MAX);
        out.extend_from_slice(data.get(skip..).unwrap_or_default());
    }
    out
}

impl Store {
    /// Stores a batch of `job`'s `attempt`'s events, `(seq, event)` in
    /// sequence order, in one transaction. Events already stored are
    /// skipped, so a retried batch changes nothing. `None` if the attempt
    /// doesn't exist or its log is already in blob storage.
    ///
    /// The log's rows are built in the same transaction (rows.rs), with the
    /// cached `models`. `max_log` is the job's log limit.
    pub async fn store_events(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        events: &[(u64, Event<'_>)],
        max_log: u64,
        models: &Models,
    ) -> Result<Option<Stored>> {
        let mut tx = self.pool.begin().await?;
        // Steps and services are shown with their job, so a batch that
        // changes them adds one to the job's version, which announces the
        // run (RUNS_CHANNEL). Log bytes don't. First, so locks are taken
        // in the order the run's transactions take them: the job, then its
        // attempt. A retried batch may add one again: harmless. A service's
        // first log adds its row, so that is a change too.
        let mut logging: Vec<String> = events
            .iter()
            .filter_map(|(_, e)| match e {
                Event::ServiceLog { service, .. } => Some(service.to_string()),
                _ => None,
            })
            .collect();
        logging.sort_unstable();
        logging.dedup();
        let new_service = !logging.is_empty()
            && sqlx::query_scalar!(
                r#"SELECT count(DISTINCT name) AS "n!" FROM job_services
                   WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = ANY($4)"#,
                org.0,
                job,
                attempt,
                &logging
            )
            .fetch_one(&mut *tx)
            .await?
                < i64::try_from(logging.len()).unwrap_or(i64::MAX);
        if new_service || events.iter().any(|(_, e)| e.shown_with_job()) {
            sqlx::query!(
                "UPDATE jobs SET version = version + 1 WHERE org_id = $1 AND id = $2",
                org.0,
                job
            )
            .execute(&mut *tx)
            .await?;
        }
        let Some(row) = sqlx::query!(
            r#"SELECT events_seq, log_received, log_len, log_stored FROM job_attempts
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3
               FOR UPDATE"#,
            org.0,
            job,
            attempt
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        if row.log_stored {
            return Ok(None);
        }
        let start_seq = from_db(row.events_seq);
        let mut seq = start_seq;
        let mut log = Building {
            received: from_db(row.log_received),
            len: from_db(row.log_len),
            data: Vec::new(),
            max: max_log,
            truncated: limit_notice(max_log),
            crossed: false,
        };
        let mut pieces = Vec::new();
        // Services' logs, by name, loaded when the batch first names them,
        // with where their bytes came from.
        let mut services: Vec<(String, Building, Vec<Piece>)> = Vec::new();
        for (s, event) in events {
            if *s <= seq {
                continue;
            }
            seq = *s;
            match event {
                Event::Log {
                    offset,
                    data,
                    at,
                    step,
                    hod,
                } => {
                    let a = log.append(*offset, data);
                    Building::pieces(a, *at, *step, *hod, &mut pieces);
                }
                Event::ServiceLog {
                    service,
                    offset,
                    data,
                    at,
                } => {
                    let i = match services.iter().position(|(n, _, _)| n == service) {
                        Some(i) => i,
                        None => {
                            let b = service_row(&mut tx, org, job, attempt, service).await?;
                            services.push((service.to_string(), b, Vec::new()));
                            services.len() - 1
                        }
                    };
                    let (_, b, p) = &mut services[i];
                    let a = b.append(*offset, data);
                    Building::pieces(a, *at, None, false, p);
                }
                Event::ServiceReady { service, image, at } => {
                    service_row(&mut tx, org, job, attempt, service).await?;
                    sqlx::query!(
                        r#"UPDATE job_services SET status = 'ready', image = $5, ready_at = $6
                           WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4
                             AND status = 'starting'"#,
                        org.0,
                        job,
                        attempt,
                        service,
                        image,
                        at
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                Event::ServiceExited { service, code, at } => {
                    service_row(&mut tx, org, job, attempt, service).await?;
                    sqlx::query!(
                        r#"UPDATE job_services SET status = 'exited', exit_code = $5, exited_at = $6
                           WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4"#,
                        org.0,
                        job,
                        attempt,
                        service,
                        code,
                        at
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                Event::StepStarted { idx, name, at } => {
                    sqlx::query!(
                        r#"INSERT INTO steps (org_id, job_id, attempt, idx, name, started_at,
                                              log_offset)
                           VALUES ($1, $2, $3, $4, $5, $6, $7)
                           ON CONFLICT (org_id, job_id, attempt, idx) DO NOTHING"#,
                        org.0,
                        job,
                        attempt,
                        idx,
                        name,
                        at,
                        to_db(log.end())
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                Event::StepFinished {
                    idx,
                    name,
                    outcome,
                    allowed,
                    exit_code,
                    reason,
                    duration_ms,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO steps (org_id, job_id, attempt, idx, name, outcome,
                                              allowed, exit_code, reason, duration_ms)
                           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                           ON CONFLICT (org_id, job_id, attempt, idx) DO UPDATE
                             SET outcome = EXCLUDED.outcome, allowed = EXCLUDED.allowed,
                                 exit_code = EXCLUDED.exit_code, reason = EXCLUDED.reason,
                                 duration_ms = EXCLUDED.duration_ms"#,
                        org.0,
                        job,
                        attempt,
                        idx,
                        name,
                        outcome,
                        *allowed,
                        *exit_code,
                        reason,
                        duration_ms
                    )
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        // Past the limit already (a retried batch, or a stop that failed):
        // the job must still stop, not only when the batch that crossed it
        // came in.
        let past_limit = log.len >= max_log;
        if seq == start_seq {
            return Ok(Some(Stored {
                events_seq: seq,
                appended: None,
                services_appended: Vec::new(),
                rows: Vec::new(),
                over_limit: past_limit,
            }));
        }
        let mut services_appended = Vec::new();
        let mut rows = Vec::new();
        for (name, mut b, p) in services {
            let chunk = b.take_chunk();
            if let Some(c) = &chunk {
                sqlx::query!(
                    r#"INSERT INTO service_log_chunks (org_id, job_id, attempt, service, "offset", data)
                       VALUES ($1, $2, $3, $4, $5, $6)"#,
                    org.0,
                    job,
                    attempt,
                    name,
                    to_db(c.offset),
                    &c.data
                )
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query!(
                r#"UPDATE job_services SET log_received = $5, log_len = $6
                   WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4"#,
                org.0,
                job,
                attempt,
                name,
                to_db(b.received),
                to_db(b.len)
            )
            .execute(&mut *tx)
            .await?;
            if let Some(c) = chunk {
                let built = rows::build(
                    &mut tx,
                    org,
                    job,
                    attempt,
                    Some(&name),
                    &c.data,
                    &p,
                    c.offset,
                    models,
                )
                .await?;
                rows.extend(built);
                services_appended.push((name, c));
            }
        }
        let appended = log.take_chunk();
        if let Some(c) = &appended {
            sqlx::query!(
                r#"INSERT INTO log_chunks (org_id, job_id, attempt, "offset", data)
                   VALUES ($1, $2, $3, $4, $5)"#,
                org.0,
                job,
                attempt,
                to_db(c.offset),
                &c.data
            )
            .execute(&mut *tx)
            .await?;
        }
        if let Some(c) = &appended {
            let built = rows::build(
                &mut tx, org, job, attempt, None, &c.data, &pieces, c.offset, models,
            )
            .await?;
            rows.extend(built);
        }
        sqlx::query!(
            r#"UPDATE job_attempts SET events_seq = $4, log_received = $5, log_len = $6
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt,
            to_db(seq),
            to_db(log.received),
            to_db(log.len)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Stored {
            events_seq: seq,
            appended,
            services_appended,
            rows,
            over_limit: log.crossed || past_limit,
        }))
    }

    /// `job`'s `attempt`'s services, in the order they appeared.
    pub async fn job_services(&self, org: OrgId, job: Uuid, attempt: i32) -> Result<Vec<Service>> {
        let rows = sqlx::query_as!(
            Service,
            r#"SELECT name, image, status, exit_code, ready_at, exited_at FROM job_services
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 ORDER BY idx"#,
            org.0,
            job,
            attempt
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Where the log of `job`'s `attempt`'s service `name` is, if it has
    /// one: `len` is the service log's; the rest is the attempt's.
    pub async fn service_log_state(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        name: &str,
    ) -> Result<Option<LogState>> {
        let row = sqlx::query!(
            r#"SELECT a.events_seq, s.log_len, a.finished_at IS NOT NULL AS "ended!", a.log_stored
               FROM job_services s JOIN job_attempts a USING (org_id, job_id, attempt)
               WHERE s.org_id = $1 AND s.job_id = $2 AND s.attempt = $3 AND s.name = $4"#,
            org.0,
            job,
            attempt,
            name
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| LogState {
            events_seq: from_db(r.events_seq),
            len: from_db(r.log_len),
            ended: r.ended,
            stored: r.log_stored,
        }))
    }

    /// The log of `job`'s `attempt`'s service `name` from `offset`, from
    /// `service_log_chunks`: empty once it is in blob storage.
    pub async fn read_service_log(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        name: &str,
        offset: u64,
    ) -> Result<Vec<u8>> {
        let rows = sqlx::query!(
            r#"SELECT "offset", data FROM service_log_chunks
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND service = $4
                 AND "offset" + length(data) > $5
               ORDER BY "offset""#,
            org.0,
            job,
            attempt,
            name,
            // Saturates: an offset past i64 must not wrap to a negative one
            // and read everything.
            to_db(offset)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(join_from(
            offset,
            rows.into_iter().map(|r| (r.offset, r.data)),
        ))
    }

    /// Where `job`'s `attempt`'s log is, if the attempt exists.
    pub async fn log_state(&self, org: OrgId, job: Uuid, attempt: i32) -> Result<Option<LogState>> {
        let row = sqlx::query!(
            r#"SELECT events_seq, log_len, finished_at IS NOT NULL AS "ended!", log_stored
               FROM job_attempts WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| LogState {
            events_seq: from_db(r.events_seq),
            len: from_db(r.log_len),
            ended: r.ended,
            stored: r.log_stored,
        }))
    }

    /// `job`'s `attempt`'s log from `offset`, from `log_chunks`: empty once
    /// it is in blob storage.
    pub async fn read_log(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        offset: u64,
    ) -> Result<Vec<u8>> {
        let rows = sqlx::query!(
            r#"SELECT "offset", data FROM log_chunks
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3
                 AND "offset" + length(data) > $4
               ORDER BY "offset""#,
            org.0,
            job,
            attempt,
            // Saturates: an offset past i64 must not wrap to a negative one
            // and read everything.
            to_db(offset)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(join_from(
            offset,
            rows.into_iter().map(|r| (r.offset, r.data)),
        ))
    }

    /// Records that `job`'s `attempt`'s log is in blob storage, and deletes
    /// its chunks.
    pub async fn mark_log_stored(&self, org: OrgId, job: Uuid, attempt: i32) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"UPDATE job_attempts SET log_stored = true
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"DELETE FROM log_chunks WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"DELETE FROM service_log_chunks WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Attempts that ended more than `older_than` ago and whose logs aren't
    /// in blob storage yet, oldest first, across orgs: what an interrupted
    /// server left to archive.
    pub async fn unarchived_logs(
        &self,
        older_than: Duration,
        limit: i64,
    ) -> Result<Vec<(OrgId, Uuid, i32)>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, job_id, attempt FROM job_attempts
               WHERE finished_at IS NOT NULL AND NOT log_stored
                 AND finished_at < hod_now() - $1::interval
               ORDER BY finished_at LIMIT $2"#,
            interval(older_than),
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (OrgId(r.org_id), r.job_id, r.attempt))
            .collect())
    }
}

/// The row of `job`'s `attempt`'s service `name`, made if it doesn't exist
/// yet, locked, as a [`Building`] for its log.
async fn service_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    name: &str,
) -> Result<Building> {
    sqlx::query!(
        r#"INSERT INTO job_services (org_id, job_id, attempt, name, idx)
           SELECT $1, $2, $3, $4, coalesce(max(idx), 0) + 1 FROM job_services
           WHERE org_id = $1 AND job_id = $2 AND attempt = $3
           ON CONFLICT (org_id, job_id, attempt, name) DO NOTHING"#,
        org.0,
        job,
        attempt,
        name
    )
    .execute(&mut **tx)
    .await?;
    let row = sqlx::query!(
        r#"SELECT log_received, log_len FROM job_services
           WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4
           FOR UPDATE"#,
        org.0,
        job,
        attempt,
        name
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(Building {
        received: from_db(row.log_received),
        len: from_db(row.log_len),
        data: Vec::new(),
        max: MAX_SERVICE_LOG,
        truncated: SERVICE_TRUNCATED.to_vec(),
        crossed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_LOG: u64 = DEFAULT_LOG_LIMIT;

    #[test]
    fn a_log_is_joined_from_where_it_is_read() {
        let chunks = || {
            vec![
                (0, b"abc".to_vec()),
                (3, b"def".to_vec()),
                (6, b"gh".to_vec()),
            ]
        };
        assert_eq!(join_from(0, chunks()), b"abcdefgh");
        // Inside a chunk, on a boundary, and past the end.
        assert_eq!(join_from(4, chunks().into_iter().skip(1)), b"efgh");
        assert_eq!(join_from(6, chunks().into_iter().skip(2)), b"gh");
        assert_eq!(join_from(9, chunks().into_iter().skip(2)), b"");
        // Past i64: nothing, not everything.
        assert_eq!(join_from(u64::MAX, chunks()), b"");
    }

    #[test]
    fn a_chunk_is_taken_from_the_stored_end() {
        let mut b = building();
        assert!(b.take_chunk().is_none());
        b.len = 10;
        b.data = b"new".to_vec();
        assert_eq!(b.end(), 13);
        let c = b.take_chunk().unwrap();
        assert_eq!((c.offset, c.data.as_slice()), (10, &b"new"[..]));
        // The end stays; the bytes now count as stored.
        assert_eq!((b.len, b.end(), b.data.len()), (13, 13, 0));
        assert!(b.take_chunk().is_none());
    }

    fn building() -> Building {
        Building {
            received: 0,
            len: 0,
            data: Vec::new(),
            max: MAX_LOG,
            truncated: limit_notice(MAX_LOG),
            crossed: false,
        }
    }

    #[test]
    fn overlaps_add_only_new_bytes_and_gaps_keep_what_arrives() {
        let mut b = building();
        b.append(0, b"hello ");
        b.append(0, b"hello ");
        b.append(6, b"world\nmore");
        b.append(6, b"world\n");
        assert_eq!(b.data, b"hello world\nmore");
        assert_eq!(b.received, 16);
        b.append(20, b"!");
        assert_eq!(b.data, b"hello world\nmore!");
        assert_eq!(b.received, 21);
    }

    #[test]
    fn a_log_is_cut_off_at_the_limit() {
        let mut b = Building {
            received: MAX_LOG - 2,
            len: MAX_LOG - 2,
            data: Vec::new(),
            max: MAX_LOG,
            truncated: limit_notice(MAX_LOG),
            crossed: false,
        };
        let notice = limit_notice(MAX_LOG);
        let a = b.append(MAX_LOG - 2, b"abcd");
        assert!(b.crossed);
        assert_eq!(a.body, 0..2);
        assert_eq!(
            a.notice,
            Some(3..2 + notice.len()),
            "the notice but its newline"
        );
        // Chunks after the cut keep counting, so offsets still line up.
        let a = b.append(MAX_LOG + 2, b"ef");
        assert!(a.body.is_empty() && a.notice.is_none());
        assert_eq!(b.received, MAX_LOG + 4);
        let mut want = b"ab".to_vec();
        want.extend_from_slice(&notice);
        assert_eq!(b.data, want);
        assert_eq!(b.end(), MAX_LOG + notice.len() as u64);
    }
}
