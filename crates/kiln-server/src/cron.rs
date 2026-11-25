//! Schedule fire times (docs/design/scheduling.md, section 2): five-field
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
use croner::parser::{CronParser, Seconds, Year};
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
        let zoned = ts.to_zoned(self.tz.clone());
        let next = self.cron.find_next_occurrence(&zoned, false).ok()?;
        OffsetDateTime::from_unix_timestamp_nanos(next.timestamp().as_nanosecond()).ok()
    }

    /// The last fire time at or before `at`, if there is one.
    pub fn latest_at_or_before(&self, at: OffsetDateTime) -> Option<OffsetDateTime> {
        let ts = Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok()?;
        let zoned = ts.to_zoned(self.tz.clone());
        let prev = self.cron.find_previous_occurrence(&zoned, true).ok()?;
        OffsetDateTime::from_unix_timestamp_nanos(prev.timestamp().as_nanosecond()).ok()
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
        if part.contains('H') {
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
mod tests {
    use super::*;
    use time::macros::datetime;

    fn spec(cron: &str, tz: &str) -> Spec {
        Spec::parse(cron, tz, "project/nightly").unwrap()
    }

    #[test]
    fn plain_cron_in_utc() {
        let s = spec("30 3 * * *", "UTC");
        assert_eq!(
            s.next_n(datetime!(2026-12-01 00:00 UTC), 2),
            [
                datetime!(2026-12-01 03:30 UTC),
                datetime!(2026-12-02 03:30 UTC)
            ]
        );
        // Strictly after.
        assert_eq!(
            s.next_after(datetime!(2026-12-01 03:30 UTC)),
            Some(datetime!(2026-12-02 03:30 UTC))
        );
    }

    #[test]
    fn macros() {
        assert_eq!(spec("@daily", "UTC").expanded(), "0 0 * * *");
        assert_eq!(spec("@hourly", "UTC").expanded(), "0 * * * *");
        assert_eq!(spec("@weekly", "UTC").expanded(), "0 0 * * 0");
        assert!(
            Spec::parse("@reboot", "UTC", "x")
                .unwrap_err()
                .contains("unknown macro")
        );
    }

    #[test]
    fn h_is_stable_per_seed_and_in_range() {
        let a = Spec::parse("H H * * *", "UTC", "app/nightly").unwrap();
        let again = Spec::parse("H H * * *", "UTC", "app/nightly").unwrap();
        assert_eq!(a.expanded(), again.expanded());
        // Different schedules mostly get different times.
        let distinct: std::collections::HashSet<String> = (0..50)
            .map(|i| {
                Spec::parse("H H * * *", "UTC", &format!("app/s{i}"))
                    .unwrap()
                    .expanded()
                    .to_string()
            })
            .collect();
        assert!(distinct.len() > 40, "{distinct:?}");
        for i in 0..200 {
            let s = Spec::parse("H H(2-4) H * H", "UTC", &format!("p/{i}")).unwrap();
            let f: Vec<u32> = s
                .expanded()
                .split(' ')
                .filter(|f| *f != "*")
                .map(|f| f.parse().unwrap())
                .collect();
            assert!(f[0] <= 59 && (2..=4).contains(&f[1]), "{f:?}");
            assert!((1..=28).contains(&f[2]) && f[3] <= 6, "{f:?}");
        }
    }

    #[test]
    fn h_steps_and_lists() {
        let s = spec("H/15 * * * *", "UTC");
        let (start, rest) = s.expanded().split_once('-').unwrap();
        assert!(start.parse::<u32>().unwrap() < 15);
        assert!(rest.starts_with("59/15 "), "{}", s.expanded());
        let s = spec("H(0-29)/10,45 * * * *", "UTC");
        assert!(s.expanded().contains("-29/10,45 "), "{}", s.expanded());
    }

    #[test]
    fn bad_expressions_say_why() {
        let err = |c: &str| Spec::parse(c, "UTC", "x").unwrap_err();
        assert!(
            err("* * * *").contains("want 5 fields"),
            "{}",
            err("* * * *")
        );
        assert!(err("0 * * * * *").contains("want 5 fields"));
        assert!(
            err("H(5-90) * * * *").contains("minute: \"H(5-90)\": the range must be within 0-59")
        );
        assert!(err("H/0 * * * *").contains("positive"));
        assert!(err("1H * * * *").contains("H must start"));
        assert!(err("61 * * * *").starts_with("cron \"61 * * * *\""));
        assert!(
            err("0 0 30 2 *").contains("never fires"),
            "{}",
            err("0 0 30 2 *")
        );
        assert!(
            Spec::parse("0 3 * * *", "Mars/Olympus", "x")
                .unwrap_err()
                .contains("unknown time zone")
        );
    }

    #[test]
    fn time_zones_and_clock_changes() {
        // 03:00 in Berlin is 02:00 UTC in winter, 01:00 UTC in summer.
        let s = spec("0 3 * * *", "Europe/Berlin");
        assert_eq!(
            s.next_after(datetime!(2026-12-01 00:00 UTC)),
            Some(datetime!(2026-12-01 02:00 UTC))
        );
        assert_eq!(
            s.next_after(datetime!(2026-07-01 00:00 UTC)),
            Some(datetime!(2026-07-01 01:00 UTC))
        );
        // Clocks skip 02:00-03:00 on 2026-03-29: 02:30 fires at 03:00 local
        // (01:00 UTC), once.
        let gap = spec("30 2 * * *", "Europe/Berlin");
        assert_eq!(
            gap.next_n(datetime!(2026-03-28 12:00 UTC), 2),
            [
                datetime!(2026-03-29 01:00 UTC),
                datetime!(2026-03-30 00:30 UTC)
            ]
        );
        // Clocks fall back 03:00 -> 02:00 on 2026-10-25: 02:30 happens
        // twice, and fires at the first.
        let fold = spec("30 2 * * *", "Europe/Berlin");
        assert_eq!(
            fold.next_n(datetime!(2026-10-24 12:00 UTC), 2),
            [
                datetime!(2026-10-25 00:30 UTC),
                datetime!(2026-10-26 01:30 UTC)
            ]
        );
    }

    #[test]
    fn slots_between() {
        let s = spec("0 * * * *", "UTC");
        let first = datetime!(2026-12-01 01:00 UTC);
        assert!(s.slots(first, datetime!(2026-12-01 00:59 UTC)).is_empty());
        assert_eq!(s.slots(first, first), [first]);
        assert_eq!(
            s.slots(first, datetime!(2026-12-01 03:30 UTC)),
            [
                first,
                datetime!(2026-12-01 02:00 UTC),
                datetime!(2026-12-01 03:00 UTC)
            ]
        );
        let every_minute = spec("* * * * *", "UTC");
        assert_eq!(
            every_minute
                .slots(first, datetime!(2027-12-01 00:00 UTC))
                .len(),
            MAX_SLOTS
        );
    }
}
