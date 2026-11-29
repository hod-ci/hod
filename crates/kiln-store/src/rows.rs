//! Log rows (docs/design/logs.md, section 6): the terminal model (kiln-log)
//! runs as each batch of log bytes is stored, in the same transaction, so
//! stored bytes and their rows commit together and a restarted server
//! carries on from the saved model.
//!
//! A log is the job attempt's (`log = ''`) or one of its services' (`log`
//! is the service's name). Final rows are kept as segments of compressed
//! JSON lines; the style table, groups and marks in tables of their own.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

use kiln_api::{GroupKind, LogRow, MarkLevel};
use kiln_log::{Kind, Model, Output, Part};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{Error, OrgId, Result, from_db, to_db};

/// Models kept in memory between batches.
const CACHED_MODELS: usize = 4096;

/// A log of an attempt: the job, the attempt, and `''` or a service's name.
type Key = (Uuid, i32, String);

/// The models of logs this server stored bytes for lately, so a batch
/// needn't restore its log's model from the database. A model is only
/// used if it has read exactly the bytes stored so far.
#[derive(Default)]
pub struct Models {
    m: Mutex<HashMap<Key, Model>>,
}

impl Models {
    fn take(&self, key: &Key) -> Option<Model> {
        self.lock().remove(key)
    }

    fn put(&self, key: Key, model: Model) {
        let mut m = self.lock();
        if m.len() >= CACHED_MODELS {
            m.clear();
        }
        m.insert(key, model);
    }

    /// Forgets an attempt's models: its logs have ended.
    pub fn forget(&self, job: Uuid, attempt: i32) {
        self.lock()
            .retain(|(j, a, _), _| (*j, *a) != (job, attempt));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Model>> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Bytes of a batch for one log, as stored: where they are in the batch's
/// new bytes, and what the runner said about them.
#[derive(Debug, Clone)]
pub(crate) struct Piece {
    pub(crate) range: Range<usize>,
    pub(crate) at: OffsetDateTime,
    pub(crate) step: Option<u32>,
    pub(crate) kiln: bool,
}

/// Rows a batch made final, and the live area after it.
#[derive(Debug, Clone, Default)]
pub struct RowBatch {
    /// The service whose log it is; `None` for the job's.
    pub service: Option<String>,
    /// Rows that became final.
    pub rows: Vec<LogRow>,
    /// Styles new to the style table: index and style.
    pub styles: Vec<(u16, kiln_api::LogStyle)>,
    /// Groups opened or closed.
    pub groups: Vec<kiln_api::LogGroup>,
    /// The live area now.
    pub live: Vec<LogRow>,
}

fn ms(t: OffsetDateTime) -> i64 {
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(0)
}

fn log_name(service: Option<&str>) -> &str {
    service.unwrap_or("")
}

/// Compresses rows as a segment: JSON lines without `plain`, which comes
/// back from the spans.
pub fn encode(rows: &[LogRow]) -> Result<Vec<u8>> {
    let mut json = Vec::new();
    for r in rows {
        let mut r = r.clone();
        if !r.spans.is_empty() {
            r.plain.clear();
        }
        serde_json::to_writer(&mut json, &r).map_err(|e| Error::Corrupt(e.to_string()))?;
        json.push(b'\n');
    }
    zstd::encode_all(json.as_slice(), 3)
        .map_err(|e| Error::Corrupt(format!("compressing rows: {e}")))
}

/// The rows of a segment.
pub fn decode(data: &[u8]) -> Result<Vec<LogRow>> {
    let json = zstd::decode_all(data).map_err(|e| Error::Corrupt(format!("log rows: {e}")))?;
    json.split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut r: LogRow =
                serde_json::from_slice(l).map_err(|e| Error::Corrupt(format!("log rows: {e}")))?;
            if r.plain.is_empty() {
                r.plain = r.spans.iter().map(|s| s.text.as_str()).collect();
            }
            Ok(r)
        })
        .collect()
}

/// A model that has read the first `fed` bytes of the log: the cached one,
/// else the saved one, brought up to `fed` from the stored chunks if it is
/// behind. `None` if the log's rows can't be built (a model saved by
/// another version).
async fn model(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    key: &Key,
    kind: Kind,
    fed: u64,
    models: &Models,
) -> Result<Option<Model>> {
    if let Some(m) = models.take(key)
        && m.fed() == fed
    {
        return Ok(Some(m));
    }
    let (job, attempt, log) = key;
    let saved = sqlx::query!(
        r#"SELECT version, fed, state FROM log_models
           WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4"#,
        org.0,
        job,
        attempt,
        log
    )
    .fetch_optional(&mut *tx)
    .await?;
    let mut m = match saved {
        None => Model::new(kind),
        Some(s) if s.version == i32::try_from(kiln_log::VERSION).unwrap_or(-1) => {
            match Model::restore(&s.state) {
                Ok(m) => m,
                Err(_) => return Ok(None),
            }
        }
        Some(_) => return Ok(None),
    };
    if m.fed() > fed {
        return Ok(None);
    }
    if m.fed() < fed {
        catch_up(tx, org, key, kind, &mut m, fed).await?;
    }
    Ok(Some(m))
}

/// Feeds a model the stored bytes between what it has read and `to`, from
/// the chunk table, with step boundaries from the steps table.
async fn catch_up(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    key: &Key,
    kind: Kind,
    m: &mut Model,
    to: u64,
) -> Result<()> {
    let (job, attempt, log) = key;
    let from = m.fed();
    let chunks: Vec<(i64, Vec<u8>)> = if kind == Kind::Job {
        sqlx::query!(
            r#"SELECT "offset", data FROM log_chunks
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3
                 AND "offset" + length(data) > $4 AND "offset" < $5
               ORDER BY "offset""#,
            org.0,
            job,
            attempt,
            to_db(from),
            to_db(to)
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| (r.offset, r.data))
        .collect()
    } else {
        sqlx::query!(
            r#"SELECT "offset", data FROM service_log_chunks
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND service = $4
                 AND "offset" + length(data) > $5 AND "offset" < $6
               ORDER BY "offset""#,
            org.0,
            job,
            attempt,
            log,
            to_db(from),
            to_db(to)
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| (r.offset, r.data))
        .collect()
    };
    let steps = if kind == Kind::Job {
        step_starts(tx, org, *job, *attempt).await?
    } else {
        Vec::new()
    };
    let bytes: Vec<(u64, Vec<u8>)> = chunks.into_iter().map(|(o, d)| (from_db(o), d)).collect();
    feed_stored(m, kind, &bytes, &steps, to);
    Ok(())
}

/// Where each step's output starts in the job's log, and when it started.
pub(crate) async fn step_starts(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    job: Uuid,
    attempt: i32,
) -> Result<Vec<(u64, u32, i64)>> {
    Ok(sqlx::query!(
        r#"SELECT idx, log_offset AS "log_offset!", started_at FROM steps
           WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log_offset IS NOT NULL
           ORDER BY log_offset, idx"#,
        org.0,
        job,
        attempt
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| {
        (
            from_db(r.log_offset),
            u32::try_from(r.idx).unwrap_or(0),
            r.started_at.map_or(0, ms),
        )
    })
    .collect())
}

/// Feeds a model stored bytes up to `to` from `chunks` (offset, bytes),
/// moving to each step where its output starts. Times are the steps'
/// starts: chunks of stored logs don't keep their own.
pub(crate) fn feed_stored(
    m: &mut Model,
    kind: Kind,
    chunks: &[(u64, Vec<u8>)],
    steps: &[(u64, u32, i64)],
    to: u64,
) {
    let mut ts = steps.first().map_or(0, |s| s.2);
    for (start, data) in chunks {
        let end = (start + data.len() as u64).min(to);
        let mut at = m.fed().max(*start);
        while at < end {
            // The next step boundary inside this chunk, if any.
            let next = steps
                .iter()
                .find(|s| s.0 > at && s.0 < end)
                .map_or(end, |s| s.0);
            if kind == Kind::Job
                && let Some(s) = steps.iter().rev().find(|s| s.0 <= at)
            {
                m.part(Part::Step(s.1));
                ts = s.2;
            }
            let lo = usize::try_from(at - start).unwrap_or(usize::MAX);
            let hi = usize::try_from(next - start).unwrap_or(usize::MAX);
            m.feed(&data[lo..hi], ts, false);
            at = next;
        }
    }
}

/// Builds the rows of a batch's new bytes for one log and stores them with
/// the model. `data` holds the batch's new bytes, `pieces` where each came
/// from, and `fed` how many bytes the log had before them. `None` if
/// nothing was built.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
    data: &[u8],
    pieces: &[Piece],
    fed: u64,
    models: &Models,
) -> Result<Option<RowBatch>> {
    if pieces.is_empty() {
        return Ok(None);
    }
    let kind = if service.is_some() {
        Kind::Service
    } else {
        Kind::Job
    };
    let key = (job, attempt, log_name(service).to_string());
    let Some(mut m) = model(tx, org, &key, kind, fed, models).await? else {
        return Ok(None);
    };
    for p in pieces {
        m.part(p.step.map_or(Part::Setup, Part::Step));
        m.feed(&data[p.range.clone()], ms(p.at), p.kiln);
    }
    let out = m.take();
    save(tx, org, &key, &m, &out, false).await?;
    let live = m.live();
    models.put(key, m);
    Ok(Some(RowBatch {
        service: service.map(String::from),
        rows: out.rows,
        styles: out.styles,
        groups: out.groups,
        live,
    }))
}

/// Stores a model's output and the model.
pub(crate) async fn save(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    key: &Key,
    m: &Model,
    out: &Output,
    finished: bool,
) -> Result<()> {
    let (job, attempt, log) = key;
    if let (Some(first), Some(last)) = (out.rows.first(), out.rows.last()) {
        let count = |level| {
            i32::try_from(
                out.rows
                    .iter()
                    .filter(|r| r.mark.as_ref().is_some_and(|m| m.level == level))
                    .count(),
            )
            .unwrap_or(i32::MAX)
        };
        sqlx::query!(
            r#"INSERT INTO log_segments (org_id, job_id, attempt, log, first_n, count, first_ts,
                                         last_ts, errors, warnings, data)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
            org.0,
            job,
            attempt,
            log,
            to_db(first.n),
            i32::try_from(out.rows.len()).unwrap_or(i32::MAX),
            first.ts.min(last.ts),
            out.rows.iter().map(|r| r.ts).max().unwrap_or(last.ts),
            count(MarkLevel::Error),
            count(MarkLevel::Warning),
            encode(&out.rows)?
        )
        .execute(&mut *tx)
        .await?;
        let (ns, levels): (Vec<i64>, Vec<String>) = out
            .rows
            .iter()
            .filter_map(|r| Some((to_db(r.n), r.mark.as_ref()?.level.as_str().to_string())))
            .unzip();
        if !ns.is_empty() {
            sqlx::query!(
                r#"INSERT INTO log_marks (org_id, job_id, attempt, log, n, level)
                   SELECT $1, $2, $3, $4, n, level FROM unnest($5::bigint[], $6::text[]) AS m(n, level)
                   ON CONFLICT DO NOTHING"#,
                org.0,
                job,
                attempt,
                log,
                &ns,
                &levels
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    if !out.styles.is_empty() {
        let (idx, styles): (Vec<i32>, Vec<serde_json::Value>) = out
            .styles
            .iter()
            .map(|(i, s)| (i32::from(*i), serde_json::to_value(s).unwrap_or_default()))
            .unzip();
        sqlx::query!(
            r#"INSERT INTO log_styles (org_id, job_id, attempt, log, idx, style)
               SELECT $1, $2, $3, $4, idx, style FROM unnest($5::integer[], $6::jsonb[]) AS s(idx, style)
               ON CONFLICT DO NOTHING"#,
            org.0,
            job,
            attempt,
            log,
            &idx,
            &styles
        )
        .execute(&mut *tx)
        .await?;
    }
    for g in &out.groups {
        let kind = match g.kind {
            GroupKind::Setup => "setup",
            GroupKind::Step => "step",
            GroupKind::Group => "group",
        };
        sqlx::query!(
            r#"INSERT INTO log_groups (org_id, job_id, attempt, log, id, parent, kind, step, title,
                                       first_n, last_n, collapsed)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
               ON CONFLICT (org_id, job_id, attempt, log, id) DO UPDATE SET last_n = EXCLUDED.last_n"#,
            org.0,
            job,
            attempt,
            log,
            i32::try_from(g.id).unwrap_or(i32::MAX),
            g.parent.and_then(|p| i32::try_from(p).ok()),
            kind,
            g.step.and_then(|s| i32::try_from(s).ok()),
            g.title,
            to_db(g.first),
            g.last.map(to_db),
            g.collapsed
        )
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query!(
        r#"INSERT INTO log_models (org_id, job_id, attempt, log, version, fed, rows, ignored,
                                   finished, state)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
           ON CONFLICT (org_id, job_id, attempt, log) DO UPDATE
             SET fed = EXCLUDED.fed, rows = EXCLUDED.rows, ignored = EXCLUDED.ignored,
                 finished = EXCLUDED.finished, state = EXCLUDED.state"#,
        org.0,
        job,
        attempt,
        log,
        i32::try_from(kiln_log::VERSION).unwrap_or(i32::MAX),
        to_db(m.fed()),
        to_db(m.rows()),
        to_db(m.ignored()),
        finished,
        m.save()
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// A segment of final rows: its range and summary, and its compressed rows
/// (`data`), or their place in the log's rows blob once archived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Its first row.
    pub first_n: u64,
    /// How many rows it holds.
    pub count: u32,
    /// Unix milliseconds of its first and last rows.
    pub first_ts: i64,
    /// See `first_ts`.
    pub last_ts: i64,
    /// Rows marked as errors.
    pub errors: u32,
    /// Rows marked as warnings.
    pub warnings: u32,
    /// The rows, compressed ([`decode`]); `None` once in the blob.
    pub data: Option<Vec<u8>>,
    /// Where the rows are in the blob: offset and length.
    pub blob: Option<(u64, u64)>,
}

impl Segment {
    /// Its last row.
    pub fn last_n(&self) -> u64 {
        self.first_n + u64::from(self.count) - 1
    }
}

/// A log's model as stored.
#[derive(Debug, Clone)]
pub struct LogModel {
    /// Final rows.
    pub rows: u64,
    /// Bytes of the stored log read.
    pub fed: u64,
    /// The log ended: no live rows, every group closed.
    pub finished: bool,
    /// The model built with another version: its rows are as they are.
    pub other_version: bool,
    /// Escape sequences and controls it didn't apply.
    pub ignored: u64,
    /// The saved model (kiln_log::Model::restore), for its live area.
    pub state: Vec<u8>,
}

fn u32_of(v: i32) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

impl crate::Store {
    /// The model of `job`'s `attempt`'s log (`service`'s, or the job's), if
    /// rows were built for it.
    pub async fn log_model(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
    ) -> Result<Option<LogModel>> {
        let r = sqlx::query!(
            r#"SELECT version, fed, rows, ignored, finished, state FROM log_models
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4"#,
            org.0,
            job,
            attempt,
            log_name(service)
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(r.map(|r| LogModel {
            rows: from_db(r.rows),
            fed: from_db(r.fed),
            finished: r.finished,
            other_version: r.version != i32::try_from(kiln_log::VERSION).unwrap_or(-1),
            ignored: from_db(r.ignored),
            state: r.state,
        }))
    }

    /// The segments of a log holding rows `from..=to`, in order.
    pub async fn log_segments(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
        from: u64,
        to: u64,
    ) -> Result<Vec<Segment>> {
        let rows = sqlx::query!(
            r#"SELECT first_n, count, first_ts, last_ts, errors, warnings, data, blob_offset, blob_len
               FROM log_segments
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4
                 AND first_n <= $6 AND first_n + count > $5
               ORDER BY first_n"#,
            org.0,
            job,
            attempt,
            log_name(service),
            to_db(from),
            to_db(to)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Segment {
                first_n: from_db(r.first_n),
                count: u32_of(r.count),
                first_ts: r.first_ts,
                last_ts: r.last_ts,
                errors: u32_of(r.errors),
                warnings: u32_of(r.warnings),
                blob: r
                    .blob_offset
                    .zip(r.blob_len)
                    .map(|(o, l)| (from_db(o), from_db(l))),
                data: r.data,
            })
            .collect())
    }

    /// A log's segments without their rows (`data` and `blob` are
    /// `None`): their ranges, times and counts, for an overview.
    pub async fn log_segment_summaries(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
    ) -> Result<Vec<Segment>> {
        let rows = sqlx::query!(
            r#"SELECT first_n, count, first_ts, last_ts, errors, warnings FROM log_segments
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4
               ORDER BY first_n"#,
            org.0,
            job,
            attempt,
            log_name(service)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Segment {
                first_n: from_db(r.first_n),
                count: u32_of(r.count),
                first_ts: r.first_ts,
                last_ts: r.last_ts,
                errors: u32_of(r.errors),
                warnings: u32_of(r.warnings),
                data: None,
                blob: None,
            })
            .collect())
    }

    /// The styles of a log's style table with these indexes.
    pub async fn log_styles(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
        idx: &[u16],
    ) -> Result<Vec<(u16, kiln_api::LogStyle)>> {
        let idx: Vec<i32> = idx.iter().map(|&i| i32::from(i)).collect();
        let rows = sqlx::query!(
            r#"SELECT idx, style FROM log_styles
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4 AND idx = ANY($5)
               ORDER BY idx"#,
            org.0,
            job,
            attempt,
            log_name(service),
            &idx
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                let style = serde_json::from_value(r.style)
                    .map_err(|e| Error::Corrupt(format!("log style: {e}")))?;
                Ok((u16::try_from(r.idx).unwrap_or(0), style))
            })
            .collect()
    }

    /// A log's groups, by ID.
    pub async fn log_groups(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
    ) -> Result<Vec<kiln_api::LogGroup>> {
        let rows = sqlx::query!(
            r#"SELECT id, parent, kind, step, title, first_n, last_n, collapsed FROM log_groups
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4
               ORDER BY id"#,
            org.0,
            job,
            attempt,
            log_name(service)
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(kiln_api::LogGroup {
                    id: u32_of(r.id),
                    parent: r.parent.map(u32_of),
                    kind: match r.kind.as_str() {
                        "setup" => GroupKind::Setup,
                        "step" => GroupKind::Step,
                        "group" => GroupKind::Group,
                        k => return Err(Error::Corrupt(format!("log group kind {k:?}"))),
                    },
                    step: r.step.map(u32_of),
                    title: r.title,
                    first: from_db(r.first_n),
                    last: r.last_n.map(from_db),
                    collapsed: r.collapsed,
                })
            })
            .collect()
    }

    /// A log's marked rows, in order: line number and level.
    pub async fn log_marks(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
    ) -> Result<Vec<(u64, MarkLevel)>> {
        let rows = sqlx::query!(
            r#"SELECT n, level FROM log_marks
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4
               ORDER BY n"#,
            org.0,
            job,
            attempt,
            log_name(service)
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                let level = match r.level.as_str() {
                    "error" => MarkLevel::Error,
                    "warning" => MarkLevel::Warning,
                    "notice" => MarkLevel::Notice,
                    l => return Err(Error::Corrupt(format!("log mark level {l:?}"))),
                };
                Ok((from_db(r.n), level))
            })
            .collect()
    }
}

impl crate::Store {
    /// Ends a log's rows once its attempt has ended: its model reads the
    /// rest of the stored log and finishes, so every row is final and every
    /// group closed. `raw` is the whole log, for a log whose chunks are
    /// already gone (one stored before rows existed). Nothing for a log
    /// already finished, or built by another model version.
    pub async fn finish_rows(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
        raw: Option<&[u8]>,
        models: &Models,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        // Taken first, as store_events does: batches and finishers of the
        // attempt's logs go one at a time.
        let Some(len) = sqlx::query_scalar!(
            r#"SELECT log_len FROM job_attempts
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3
               FOR UPDATE"#,
            org.0,
            job,
            attempt
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        let len = match service {
            None => from_db(len),
            Some(name) => sqlx::query_scalar!(
                r#"SELECT log_len FROM job_services
                   WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4"#,
                org.0,
                job,
                attempt,
                name
            )
            .fetch_optional(&mut *tx)
            .await?
            .map_or(0, from_db),
        };
        let finished = sqlx::query_scalar!(
            r#"SELECT finished FROM log_models
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4"#,
            org.0,
            job,
            attempt,
            log_name(service)
        )
        .fetch_optional(&mut *tx)
        .await?;
        if finished == Some(true) || (finished.is_none() && len == 0) {
            return Ok(());
        }
        let kind = if service.is_some() {
            Kind::Service
        } else {
            Kind::Job
        };
        let key = (job, attempt, log_name(service).to_string());
        let Some(mut m) = model(&mut tx, org, &key, kind, len, models).await? else {
            return Ok(());
        };
        if m.fed() < len
            && let Some(raw) = raw
        {
            let steps = if kind == Kind::Job {
                step_starts(&mut tx, org, job, attempt).await?
            } else {
                Vec::new()
            };
            feed_stored(&mut m, kind, &[(0, raw.to_vec())], &steps, len);
        }
        m.finish();
        let out = m.take();
        save(&mut tx, org, &key, &m, &out, true).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Replaces a log's segments that are still in the database with
    /// `segments`, which are in its rows blob: the archive's last step.
    pub async fn move_segments_to_blob(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        service: Option<&str>,
        segments: &[Segment],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let log = log_name(service);
        sqlx::query!(
            r#"DELETE FROM log_segments
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND log = $4 AND data IS NOT NULL"#,
            org.0,
            job,
            attempt,
            log
        )
        .execute(&mut *tx)
        .await?;
        for s in segments {
            let (offset, len) = s
                .blob
                .ok_or_else(|| Error::Corrupt("a segment with no place in the blob".into()))?;
            sqlx::query!(
                r#"INSERT INTO log_segments (org_id, job_id, attempt, log, first_n, count, first_ts,
                                             last_ts, errors, warnings, blob_offset, blob_len)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                   ON CONFLICT DO NOTHING"#,
                org.0,
                job,
                attempt,
                log,
                to_db(s.first_n),
                i32::try_from(s.count).unwrap_or(i32::MAX),
                s.first_ts,
                s.last_ts,
                i32::try_from(s.errors).unwrap_or(i32::MAX),
                i32::try_from(s.warnings).unwrap_or(i32::MAX),
                to_db(offset),
                to_db(len)
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
