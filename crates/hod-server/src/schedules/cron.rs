//! Schedule fire times (design/scheduling.md, section 2): five-field
//! cron expressions read in an IANA time zone, with Jenkins' `H`.
//!
//! `H` stands for one value of its field, hashed from the schedule's
//! identity: `H 3 * * *` fires at the same minute past 3 every day, but
//! another schedule's minute is likely another. Schedules spread out over
//! the hour without anyone picking minutes, and fire times stay
//! predictable, unlike a random delay. `H(0-29)` picks within a range, and
//! `H/15` picks the offset of a step (`H/15` in minutes is one of `0-59/15`
//! … `14-59/15`).
//!
//! Parsing and the calendar maths are croner's, and time zones jiff's, with
//! its database built in. When clocks skip forward, a time in the gap fires
//! at the first valid time after it; when they fall back, a time that
//! happens twice fires once (croner follows the Open Cron Pattern
//! Specification and Vixie cron).

use std::fmt;

use croner::Cron;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use time::OffsetDateTime;

/// A parsed schedule: when it fires.
#[derive(Clone)]
pub struct Spec {
    cron: Cron,
    tz: TimeZone,
    /// The expression with `H` and macros replaced.
    expanded: String,
}

impl fmt::Debug for Spec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spec")
            .field("cron", &self.expanded)
            .field("tz", &self.tz.iana_name())
            .finish()
    }
}

/// Each field's name and the values `H` picks from. Days of the month stop
/// at 28, as in Jenkins, so `H` fires in every month.
const FIELDS: [(&str, u32, u32); 5] = [
    ("minute", 0, 59),
    ("hour", 0, 23),
    ("day of month", 1, 28),
    ("month", 1, 12),
    ("day of week", 0, 6),
];

/// The most fire times [`Spec::slots`] counts.
pub const MAX_SLOTS: usize = 10_000;

impl Spec {
    /// Parses `cron` in time zone `tz` (an IANA name, such as `UTC` or
    /// `Europe/Berlin`), with `H` hashed from `seed`. The error says what
    /// is wrong, for people.
    pub fn parse(cron: &str, tz: &str, seed: &str) -> Result<Spec, String> {
        let tz = TimeZone::get(tz).map_err(|_| {
            format!("unknown time zone {tz:?}: use an IANA name, such as UTC or Europe/Berlin")
        })?;
        let expanded = expand(cron, seed)?;
        let parsed = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            // Lists and ranges of fixed times are fixed-time jobs too, so
            // `0 1,13 * * *` fires once when clocks fall back (Vixie cron).
            .fixed_time_rule(FixedTimeRule::NoWildcard)
            .build()
            .parse(&expanded)
            .map_err(|e| format!("cron {cron:?}: {e}"))?;
        let spec = Spec {
            cron: parsed,
            tz,
            expanded,
        };
        if spec.next_after(OffsetDateTime::UNIX_EPOCH).is_none() {
            return Err(format!("cron {cron:?} never fires"));
        }
        Ok(spec)
    }

    /// The expression as fire times are worked out from: `H` replaced by
    /// its values, and `@daily` and the like by their fields.
    pub fn expanded(&self) -> &str {
        &self.expanded
    }

    /// The first fire time after `after`, if there is one.
    pub fn next_after(&self, after: OffsetDateTime) -> Option<OffsetDateTime> {
        let ts = Timestamp::from_nanosecond(after.unix_timestamp_nanos()).ok()?;
        let zoned = ts.to_zoned_datetime(self.tz.clone());
        let next = self.cron.find_next_occurrence(&zoned, false).ok()?;
        OffsetDateTime::from_unix_timestamp_nanos(next.timestamp().as_nanosecond()).ok()
    }

    /// The last fire time at or before `at`, if there is one.
    pub fn latest_at_or_before(&self, at: OffsetDateTime) -> Option<OffsetDateTime> {
        let ts = Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok()?;
        let zoned = ts.to_zoned_datetime(self.tz.clone());
        let prev = self.cron.find_previous_occurrence(&zoned, true).ok()?;
        OffsetDateTime::from_unix_timestamp_nanos(prev.timestamp().as_nanosecond()).ok()
    }

    /// `t` if it is a fire time, else the first one after it. A schedule's
    /// `next_fire_at` is only where to look again (a parked schedule's is
    /// not a slot), so a tick plans from this.
    pub fn first_at_or_after(&self, t: OffsetDateTime) -> Option<OffsetDateTime> {
        if self.latest_at_or_before(t) == Some(t) {
            Some(t)
        } else {
            self.next_after(t)
        }
    }

    /// The next `n` fire times after `after`.
    pub fn next_n(&self, after: OffsetDateTime, n: usize) -> Vec<OffsetDateTime> {
        std::iter::successors(self.next_after(after), |t| self.next_after(*t))
            .take(n)
            .collect()
    }

    /// The fire times from `first` (itself one) up to `now`, at most
    /// [`MAX_SLOTS`]: the slots a tick finds due. Empty if `first` is after
    /// `now`.
    pub fn slots(&self, first: OffsetDateTime, now: OffsetDateTime) -> Vec<OffsetDateTime> {
        if first > now {
            return Vec::new();
        }
        std::iter::successors(Some(first), |t| self.next_after(*t))
            .take_while(|t| *t <= now)
            .take(MAX_SLOTS)
            .collect()
    }
}

/// `cron` with macros and `H` replaced, after checking it has five fields.
fn expand(cron: &str, seed: &str) -> Result<String, String> {
    let cron = cron.trim();
    let cron = match cron {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        c if c.starts_with('@') => {
            return Err(format!(
                "cron {c:?}: unknown macro; use @hourly, @daily, @weekly, @monthly or @yearly"
            ));
        }
        c => c,
    };
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron {cron:?}: want 5 fields (minute hour day-of-month month day-of-week), got {}",
            fields.len()
        ));
    }
    let mut out = Vec::with_capacity(5);
    for (i, (field, (name, lo, hi))) in fields.iter().zip(FIELDS).enumerate() {
        let parts: Result<Vec<String>, String> = field
            .split(',')
            .map(|p| expand_h(p, lo, hi, hash(seed, i)))
            .collect();
        out.push(
            parts
                .map_err(|e| format!("cron {cron:?}: {name}: {e}"))?
                .join(","),
        );
    }
    Ok(out.join(" "))
}

/// One comma-separated part of a field with `H` replaced: `H`, `H(a-b)`,
/// `H/n` or `H(a-b)/n`. Parts without `H` stay as they are.
fn expand_h(part: &str, lo: u32, hi: u32, hash: u64) -> Result<String, String> {
    let Some(rest) = part.strip_prefix('H') else {
        // An `H` next to a letter is part of a day or month name (`THU`),
        // which croner reads.
        let b = part.as_bytes();
        let in_name = |i: usize| {
            (i > 0 && b[i - 1].is_ascii_alphabetic())
                || b.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
        };
        if (0..b.len()).any(|i| b[i] == b'H' && !in_name(i)) {
            return Err(format!("{part:?}: H must start the value"));
        }
        return Ok(part.to_string());
    };
    let (range, step) = match rest.split_once('/') {
        Some((r, s)) => (r, Some(s)),
        None => (rest, None),
    };
    let (lo, hi) = match range {
        "" => (lo, hi),
        r => {
            let inner = r
                .strip_prefix('(')
                .and_then(|r| r.strip_suffix(')'))
                .ok_or_else(|| format!("{part:?}: write H, H(a-b), H/n or H(a-b)/n"))?;
            let (a, b) = inner
                .split_once('-')
                .ok_or_else(|| format!("{part:?}: H(a-b) needs a range"))?;
            let num = |s: &str| {
                s.trim()
                    .parse::<u32>()
                    .map_err(|_| format!("{part:?}: {s:?} isn't a number"))
            };
            let (a, b) = (num(a)?, num(b)?);
            if a > b || a < lo || b > hi {
                return Err(format!("{part:?}: the range must be within {lo}-{hi}"));
            }
            (a, b)
        }
    };
    let span = u64::from(hi - lo) + 1;
    match step {
        None => Ok((u64::from(lo) + hash % span).to_string()),
        Some(s) => {
            let step: u32 = s
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("{part:?}: the step must be a positive number"))?;
            let start = u64::from(lo) + hash % u64::from(step).min(span);
            Ok(format!("{start}-{hi}/{step}"))
        }
    }
}

/// FNV-1a of the seed and the field's index: stable across servers and
/// releases, unlike std's hasher.
fn hash(seed: &str, field: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed
        .bytes()
        .chain(std::iter::once(b'/'))
        .chain(field.to_le_bytes())
    {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests;
