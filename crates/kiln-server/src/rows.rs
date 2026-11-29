//! Reading log rows (docs/design/logs.md, section 5): final rows from their
//! segments, in the database while the attempt runs and in the log's rows
//! blob after; the live area from the saved model; the groups with their
//! steps' names. The API and the rows stream read through here.

use std::collections::{BTreeMap, BTreeSet};

use kiln_api::{
    GroupKind, JobStatus, LogBucket, LogGroup, LogHit, LogOverview, LogRow, LogSearch, LogStyle,
    MarkLevel,
};
use kiln_store::OrgId;
use kiln_store::rows::decode;
use uuid::Uuid;

use crate::App;

/// The most rows one read returns.
pub const MAX_PAGE: u64 = 5000;

/// One log of one attempt: the job's, or a service's.
#[derive(Debug, Clone)]
pub struct LogRef {
    /// The org.
    pub org: OrgId,
    /// The job.
    pub job: Uuid,
    /// The attempt.
    pub attempt: i32,
    /// The service whose log it is; `None` for the job's.
    pub service: Option<String>,
}

/// Where a log's rows are.
#[derive(Debug, Clone, Default)]
pub struct RowsState {
    /// Final rows so far.
    pub total: u64,
    /// Every row is final and `total` won't grow.
    pub complete: bool,
    /// The live area, while the log runs.
    pub live: Vec<LogRow>,
}

impl LogRef {
    fn service(&self) -> Option<&str> {
        self.service.as_deref()
    }

    /// Whether the attempt has ended (or will never run: another attempt
    /// replaced it).
    pub async fn ended(&self, app: &App) -> Result<bool, crate::Error> {
        if let Some(s) = app
            .store
            .log_state(self.org, self.job, self.attempt)
            .await?
        {
            return Ok(s.ended);
        }
        let job = app.store.job_lease(self.org, self.job).await?;
        Ok(job.is_none_or(|j| j.status == JobStatus::Ended || j.attempt > self.attempt))
    }

    /// The log's state: how many rows are final, whether that is all, and
    /// the live area. An ended log archived before rows existed gets them
    /// first.
    pub async fn state(&self, app: &App) -> Result<RowsState, crate::Error> {
        let ended = self.ended(app).await?;
        if ended {
            crate::logs::ensure_rows(app, self.org, self.job, self.attempt, self.service()).await?;
        }
        let model = app
            .store
            .log_model(self.org, self.job, self.attempt, self.service())
            .await?;
        Ok(match model {
            Some(m) => {
                let live = if m.finished {
                    Vec::new()
                } else {
                    kiln_log::Model::restore(&m.state)
                        .map(|m| m.live())
                        .unwrap_or_default()
                };
                RowsState {
                    total: m.rows,
                    complete: ended && (m.finished || m.other_version),
                    live,
                }
            }
            // No rows: nothing was stored, or an ended log's rows are on
            // their way (the archiver finishes them).
            None => RowsState {
                total: 0,
                complete: ended && self.stored_len(app).await? == 0,
                live: Vec::new(),
            },
        })
    }

    async fn stored_len(&self, app: &App) -> Result<u64, crate::Error> {
        Ok(match self.service() {
            None => {
                app.store
                    .log_state(self.org, self.job, self.attempt)
                    .await?
            }
            Some(name) => {
                app.store
                    .service_log_state(self.org, self.job, self.attempt, name)
                    .await?
            }
        }
        .map_or(0, |s| s.len))
    }

    /// Final rows `from..=to`.
    pub async fn rows(&self, app: &App, from: u64, to: u64) -> Result<Vec<LogRow>, crate::Error> {
        if from > to {
            return Ok(Vec::new());
        }
        let segments = app
            .store
            .log_segments(self.org, self.job, self.attempt, self.service(), from, to)
            .await?;
        let mut out = Vec::new();
        for s in segments {
            let rows = match (&s.data, s.blob) {
                (Some(data), _) => decode(data)?,
                (None, Some((offset, len))) => {
                    let key =
                        crate::logs::rows_key(self.org, self.job, self.attempt, self.service())?;
                    let bytes = app
                        .blobs
                        .read_range(&key, offset..offset + len)
                        .await?
                        .ok_or_else(|| format!("the rows blob {key} is missing"))?;
                    decode(&bytes)?
                }
                (None, None) => Vec::new(),
            };
            out.extend(rows.into_iter().filter(|r| (from..=to).contains(&r.n)));
        }
        Ok(out)
    }

    /// The styles `rows` use, but those in `known`, by index.
    pub async fn styles(
        &self,
        app: &App,
        rows: &[&[LogRow]],
        known: &BTreeSet<u16>,
    ) -> Result<BTreeMap<u16, LogStyle>, crate::Error> {
        let want: BTreeSet<u16> = rows
            .iter()
            .flat_map(|rs| rs.iter())
            .flat_map(|r| r.spans.iter().map(|s| s.style))
            .filter(|s| *s != 0 && !known.contains(s))
            .collect();
        if want.is_empty() {
            return Ok(BTreeMap::new());
        }
        let want: Vec<u16> = want.into_iter().collect();
        Ok(app
            .store
            .log_styles(self.org, self.job, self.attempt, self.service(), &want)
            .await?
            .into_iter()
            .collect())
    }

    /// The log's groups, steps' titled with their names.
    pub async fn groups(&self, app: &App) -> Result<Vec<LogGroup>, crate::Error> {
        let mut groups = app
            .store
            .log_groups(self.org, self.job, self.attempt, self.service())
            .await?;
        if groups.iter().any(|g| g.kind == GroupKind::Step) {
            let steps = app
                .store
                .job_steps(self.org, self.job, self.attempt)
                .await?;
            for g in &mut groups {
                if g.kind == GroupKind::Step
                    && let Some(s) = steps.iter().find(|s| u32::try_from(s.index).ok() == g.step)
                {
                    g.title.clone_from(&s.name);
                }
            }
        }
        Ok(groups)
    }
}

/// Rows a search scans per request at most; it says where to go on.
const SEARCH_BUDGET: u64 = 500_000;
/// Rows read from the store at a time while searching.
const SEARCH_BATCH: u64 = 20_000;
/// Matches reported per row at most.
const MAX_RANGES: usize = 100;
/// The most buckets an overview has.
pub const MAX_BUCKETS: u64 = 2000;

/// What a search looks for.
pub struct Query {
    /// The text, or a regular expression.
    pub q: String,
    /// `q` is a regular expression (Rust's `regex` syntax).
    pub regex: bool,
    /// Upper and lower case differ.
    pub case: bool,
}

impl Query {
    /// The matcher, or why the expression is no good.
    pub fn matcher(&self) -> Result<regex::Regex, String> {
        let pattern = if self.regex {
            self.q.clone()
        } else {
            regex::escape(&self.q)
        };
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(!self.case)
            // Patterns come from anyone who can read the log: bounded.
            .size_limit(1 << 20)
            .dfa_size_limit(1 << 20)
            .build()
            .map_err(|e| e.to_string())
    }
}

/// Where `re` matches `text`, in characters.
fn ranges(re: &regex::Regex, text: &str) -> Vec<[u32; 2]> {
    // Characters counted on from the last match, not from the row's start
    // each time: a long row with many matches stays linear.
    let (mut byte, mut chars) = (0, 0usize);
    let mut char_at = |to: usize| {
        chars += text[byte..to].chars().count();
        byte = to;
        u32::try_from(chars).unwrap_or(u32::MAX)
    };
    re.find_iter(text)
        .filter(|m| !m.is_empty())
        .take(MAX_RANGES)
        .map(|m| {
            let start = char_at(m.start());
            [start, char_at(m.end())]
        })
        .collect()
}

impl LogRef {
    /// The final rows from `from` on that match `re`: at most `limit`, and
    /// at most [`SEARCH_BUDGET`] rows scanned.
    pub async fn search(
        &self,
        app: &App,
        re: &regex::Regex,
        from: u64,
        limit: usize,
    ) -> Result<LogSearch, crate::Error> {
        let total = self.state(app).await?.total;
        let mut hits = Vec::new();
        let mut at = from.max(1);
        let stop = total.min(at.saturating_add(SEARCH_BUDGET - 1));
        while at <= stop {
            let to = stop.min(at + SEARCH_BATCH - 1);
            for r in self.rows(app, at, to).await? {
                let ranges = ranges(re, &r.plain);
                if !ranges.is_empty() {
                    hits.push(LogHit { n: r.n, ranges });
                    if hits.len() == limit {
                        let next = (r.n < total).then_some(r.n + 1);
                        return Ok(LogSearch { hits, next, total });
                    }
                }
            }
            at = to + 1;
        }
        let next = (stop < total).then_some(stop + 1);
        Ok(LogSearch { hits, next, total })
    }

    /// The log in `buckets` runs of rows: their times, marks and steps.
    pub async fn overview(&self, app: &App, buckets: u64) -> Result<LogOverview, crate::Error> {
        let total = self.state(app).await?.total;
        let segments = app
            .store
            .log_segment_summaries(self.org, self.job, self.attempt, self.service())
            .await?;
        let marks = app
            .store
            .log_marks(self.org, self.job, self.attempt, self.service())
            .await?;
        let steps: Vec<LogGroup> = self
            .groups(app)
            .await?
            .into_iter()
            .filter(|g| g.kind == GroupKind::Step)
            .collect();
        let first_error = marks
            .iter()
            .find(|(_, l)| *l == MarkLevel::Error)
            .map(|(n, _)| *n);
        let buckets = buckets.clamp(1, MAX_BUCKETS).min(total);
        let mut out = Vec::new();
        for i in 0..buckets {
            // Rows 1..=total split as evenly as whole rows allow.
            let first = i * total / buckets + 1;
            let last = (i + 1) * total / buckets;
            let over: Vec<_> = segments
                .iter()
                .filter(|s| s.first_n <= last && s.last_n() >= first)
                .collect();
            let count = |level| {
                let n = marks
                    .iter()
                    .filter(|(n, l)| *l == level && (first..=last).contains(n))
                    .count();
                u32::try_from(n).unwrap_or(u32::MAX)
            };
            out.push(LogBucket {
                first,
                last,
                first_ts: over.iter().map(|s| s.first_ts).min().unwrap_or(0),
                last_ts: over.iter().map(|s| s.last_ts).max().unwrap_or(0),
                errors: count(MarkLevel::Error),
                warnings: count(MarkLevel::Warning),
                step: steps
                    .iter()
                    .find(|g| g.first <= first && g.last.is_none_or(|l| first <= l))
                    .and_then(|g| g.step),
            });
        }
        Ok(LogOverview {
            total,
            buckets: out,
            first_error,
        })
    }
}

/// Rows without their spans, for `fields=plain`.
pub fn plain(rows: &mut [LogRow]) {
    for r in rows {
        r.spans.clear();
    }
}
