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

use crate::runners::interval;
use crate::{OrgId, Result, Store};

/// The advisory lock of the log archiver's sweep, so one server runs it.
pub const LOG_ARCHIVE_LOCK: i64 = 0x6b69_6c6e_6c6f_6773; // "kilnlogs"

/// An attempt's log is cut off at this size; the rest of its output is
/// dropped, so a runaway job can't fill the database.
pub const MAX_LOG: u64 = 64 << 20;
/// What a cut-off log ends with.
pub const TRUNCATED: &[u8] = b"\nkiln: the log is longer than 64 MiB; the rest was dropped\n";

/// One runner event of a batch.
#[derive(Debug, Clone)]
pub enum Event<'a> {
    /// Log bytes at `offset` in the runner's log stream.
    Log {
        /// Where they start in the runner's stream.
        offset: u64,
        /// The bytes, ANSI codes kept.
        data: &'a [u8],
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
}

impl Building {
    /// Adds a chunk at `offset` in the runner's stream: only its bytes past
    /// what was received, cut off at [`MAX_LOG`].
    fn append(&mut self, offset: u64, chunk: &[u8]) {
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
        if stored >= MAX_LOG {
            return;
        }
        let room = usize::try_from(MAX_LOG - stored).unwrap_or(usize::MAX);
        if new.len() < room {
            self.data.extend_from_slice(new);
        } else {
            self.data.extend_from_slice(&new[..room]);
            self.data.extend_from_slice(TRUNCATED);
        }
    }

    /// The stored log's length so far.
    fn end(&self) -> u64 {
        self.len + self.data.len() as u64
    }
}

impl Store {
    /// Stores a batch of `job`'s `attempt`'s events, `(seq, event)` in
    /// sequence order, in one transaction. Events already stored are
    /// skipped, so a retried batch changes nothing. `None` if the attempt
    /// doesn't exist or its log is already in blob storage.
    pub async fn store_events(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        events: &[(u64, Event<'_>)],
    ) -> Result<Option<Stored>> {
        let mut tx = self.pool.begin().await?;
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
        let start_seq = row.events_seq as u64;
        let mut seq = start_seq;
        let mut log = Building {
            received: row.log_received as u64,
            len: row.log_len as u64,
            data: Vec::new(),
        };
        for (s, event) in events {
            if *s <= seq {
                continue;
            }
            seq = *s;
            match event {
                Event::Log { offset, data } => log.append(*offset, data),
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
                        log.end() as i64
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
        if seq == start_seq {
            return Ok(Some(Stored {
                events_seq: seq,
                appended: None,
            }));
        }
        let appended = (!log.data.is_empty()).then(|| Chunk {
            offset: log.len,
            data: std::mem::take(&mut log.data),
        });
        if let Some(c) = &appended {
            sqlx::query!(
                r#"INSERT INTO log_chunks (org_id, job_id, attempt, "offset", data)
                   VALUES ($1, $2, $3, $4, $5)"#,
                org.0,
                job,
                attempt,
                c.offset as i64,
                &c.data
            )
            .execute(&mut *tx)
            .await?;
        }
        let len = appended
            .as_ref()
            .map_or(log.len, |c| c.offset + c.data.len() as u64);
        sqlx::query!(
            r#"UPDATE job_attempts SET events_seq = $4, log_received = $5, log_len = $6
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt,
            seq as i64,
            log.received as i64,
            len as i64
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Stored {
            events_seq: seq,
            appended,
        }))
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
            events_seq: r.events_seq as u64,
            len: r.log_len as u64,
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
            offset as i64
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::new();
        for r in rows {
            let start = r.offset as u64;
            let skip = usize::try_from(offset.saturating_sub(start)).unwrap_or(usize::MAX);
            out.extend_from_slice(r.data.get(skip..).unwrap_or_default());
        }
        Ok(out)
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
                 AND finished_at < now() - $1::interval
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

#[cfg(test)]
mod tests {
    use super::*;

    fn building() -> Building {
        Building {
            received: 0,
            len: 0,
            data: Vec::new(),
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
        };
        b.append(MAX_LOG - 2, b"abcd");
        // Chunks after the cut keep counting, so offsets still line up.
        b.append(MAX_LOG + 2, b"ef");
        assert_eq!(b.received, MAX_LOG + 4);
        let mut want = b"ab".to_vec();
        want.extend_from_slice(TRUNCATED);
        assert_eq!(b.data, want);
        assert_eq!(b.end(), MAX_LOG + TRUNCATED.len() as u64);
    }
}
