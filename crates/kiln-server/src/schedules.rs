//! Firing schedules (docs/design/scheduling.md, ADR-0017). Two loops run on
//! every server:
//!
//! - **Ticks** find schedules whose next slot is due, record the slot as a
//!   fire and move the schedule on, in one transaction
//!   ([`kiln_store::schedules::TickTx`]): each slot is recorded once, however
//!   many servers tick. After downtime only the latest missed slot fires,
//!   and only within the schedule's catch-up window; the others are recorded
//!   together as one skipped fire.
//! - **Fires** are taken one at a time, across servers, and start their run
//!   the way a webhook delivery does ([`trigger::start`]), marked done in
//!   the run's transaction. A fetch that fails is retried until the
//!   catch-up window closes.
//!
//! Both take the time as an argument, so tests move the clock.

use std::sync::Arc;
use std::time::Duration;

use kiln_forge::DiffBase;
use kiln_pipeline::ir;
use kiln_store::Store;
use kiln_store::schedules::{ClaimedFire, DueSchedule, FireStatus, Overlap, TickTx};
use time::OffsetDateTime;
use tracing::Instrument;
use uuid::Uuid;

use crate::App;
use crate::cron::{MAX_SLOTS, Spec};
use crate::trigger::{self, Origin, Source, Started};

/// The longest the tick loop sleeps: it also wakes for its next slot, and
/// when a schedule changes.
const MAX_TICK_WAIT: Duration = Duration::from_secs(30);

/// How long the tick loop waits after a tick failed.
const TICK_RETRY: Duration = Duration::from_secs(5);

/// How often the fire loop looks for fires whose retry is due, besides
/// being woken for new ones.
const FIRE_POLL: Duration = Duration::from_secs(10);

/// How long a server holds a fire it took before another may take it: more
/// than a fetch and a compile take.
pub const HOLD: Duration = Duration::from_secs(5 * 60);

/// How long ended fires are kept.
const KEEP_FIRES: Duration = Duration::from_secs(30 * 86_400);

/// Schedules claimed per tick transaction.
const TICK_BATCH: i64 = 100;

/// How many times a run-now fire is tried: it has no catch-up window.
const MANUAL_ATTEMPTS: i32 = 5;

/// What wakes the schedule loops.
#[derive(Debug, Default)]
pub struct ScheduleWake {
    /// A schedule was created or changed: the next slot may be sooner.
    pub tick: tokio::sync::Notify,
    /// A fire is pending.
    pub fires: tokio::sync::Notify,
}

/// The seed `H` hashes, per schedule: its project's ID and its name.
pub fn seed(project_id: Uuid, name: &str) -> String {
    format!("{project_id}/{name}")
}

/// A schedule's spec, parsed with its seed.
pub fn spec(project_id: Uuid, name: &str, cron: &str, tz: &str) -> Result<Spec, String> {
    Spec::parse(cron, tz, &seed(project_id, name))
}

/// Ticks until the server stops.
pub async fn tick_loop(app: Arc<App>) {
    loop {
        let now = OffsetDateTime::now_utc();
        let failed = match tick(&app.store, now).await {
            Ok(_) => false,
            Err(e) => {
                tracing::warn!(error = %e, "ticking schedules failed");
                true
            }
        };
        let wait = match app.store.next_slot().await {
            // The slot that failed is still due: don't retry it at once.
            Ok(_) if failed => TICK_RETRY,
            Ok(Some(at)) => {
                let until = at - OffsetDateTime::now_utc();
                Duration::try_from(until)
                    .unwrap_or(Duration::ZERO)
                    .min(MAX_TICK_WAIT)
            }
            Ok(None) => MAX_TICK_WAIT,
            Err(e) => {
                tracing::warn!(error = %e, "finding the next schedule slot failed");
                MAX_TICK_WAIT
            }
        };
        let _ = tokio::time::timeout(wait, app.schedules_wake.tick.notified()).await;
    }
}

/// Records every slot due at `now` and moves the schedules on. Returns how
/// many schedules were due.
pub async fn tick(store: &Store, now: OffsetDateTime) -> Result<usize, kiln_store::Error> {
    let mut n = 0;
    loop {
        let mut tx = store.begin_tick().await?;
        let due = tx.due(now, TICK_BATCH).await?;
        for s in &due {
            tick_one(&mut tx, s, now).await?;
        }
        tx.commit().await?;
        n += due.len();
        if due.len() < usize::try_from(TICK_BATCH).unwrap_or(usize::MAX) {
            return Ok(n);
        }
    }
}

async fn tick_one(
    tx: &mut TickTx,
    s: &DueSchedule,
    now: OffsetDateTime,
) -> Result<(), kiln_store::Error> {
    let spec = match spec(s.project_id, &s.name, &s.cron, &s.timezone) {
        Ok(spec) => spec,
        Err(e) => {
            // Checked when it was saved; a time zone can still leave the
            // database. Try again in an hour, in case a server knows it.
            let why = format!("the schedule doesn't parse any more: {e}");
            tx.record(s, s.next_fire_at, FireStatus::Skipped, &why)
                .await?;
            return tx.advance(s, now + Duration::from_secs(3600)).await;
        }
    };
    let plan = plan_slots(&spec, s.next_fire_at, now, s.catch_up);
    if let Some(m) = &plan.missed {
        tx.record(
            s,
            m.first,
            FireStatus::Skipped,
            &m.reason(plan.fire.is_some(), s.catch_up),
        )
        .await?;
    }
    if let Some(slot) = plan.fire {
        tx.record(s, slot, FireStatus::Pending, "").await?;
    }
    let next = spec.next_after(now).unwrap_or(FAR_FUTURE);
    tx.advance(s, next).await
}

/// Where a schedule that never fires again is parked.
const FAR_FUTURE: OffsetDateTime = time::macros::datetime!(9999-01-01 00:00 UTC);

/// What a tick does with a schedule's due slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPlan {
    /// The slot that fires: the latest due one, if within the catch-up
    /// window.
    pub fire: Option<OffsetDateTime>,
    /// The slots that don't.
    pub missed: Option<Missed>,
}

/// Due slots that don't fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missed {
    /// The first.
    pub first: OffsetDateTime,
    /// The last.
    pub last: OffsetDateTime,
    /// How many, at least.
    pub count: usize,
    /// There were more than [`MAX_SLOTS`]: `count` is a floor.
    pub capped: bool,
}

impl Missed {
    fn reason(&self, latest_fired: bool, catch_up: Duration) -> String {
        let fmt = |t: OffsetDateTime| {
            let f = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute] UTC");
            t.to_offset(time::UtcOffset::UTC)
                .format(f)
                .unwrap_or_default()
        };
        let n = if self.capped {
            format!("over {}", self.count)
        } else {
            self.count.to_string()
        };
        let slots = if self.count == 1 && !self.capped {
            format!("1 slot ({})", fmt(self.first))
        } else {
            format!("{n} slots ({} to {})", fmt(self.first), fmt(self.last))
        };
        if latest_fired {
            format!("{slots} missed while no server was running; only the latest fires")
        } else {
            format!(
                "{slots} missed while no server was running, all over the catch-up window ({}) ago",
                humantime(catch_up)
            )
        }
    }
}

/// `1h`, `90m`, `45s`: a duration as the CLI takes it.
pub fn humantime(d: Duration) -> String {
    let s = d.as_secs();
    if s != 0 && s.is_multiple_of(3600) {
        format!("{}h", s / 3600)
    } else if s != 0 && s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// The due slots from `first` (the schedule's next slot) to `now`: the
/// latest fires if it is at most `catch_up` old; the rest are missed.
pub fn plan_slots(
    spec: &Spec,
    first: OffsetDateTime,
    now: OffsetDateTime,
    catch_up: Duration,
) -> SlotPlan {
    let slots = spec.slots(first, now);
    if slots.is_empty() {
        return SlotPlan {
            fire: None,
            missed: None,
        };
    }
    let capped = slots.len() >= MAX_SLOTS;
    // Past MAX_SLOTS the list stops short of now: ask for the latest.
    let latest = if capped {
        spec.latest_at_or_before(now)
            .filter(|t| *t >= first)
            .unwrap_or(slots[slots.len() - 1])
    } else {
        slots[slots.len() - 1]
    };
    let fires = now - latest <= catch_up;
    let missed: Vec<OffsetDateTime> = slots
        .iter()
        .copied()
        .filter(|t| !(fires && *t == latest))
        .collect();
    let last = match (capped, fires) {
        (false, _) => missed.last().copied(),
        (true, false) => Some(latest),
        (true, true) => spec
            .latest_at_or_before(latest - Duration::from_secs(1))
            .or(missed.last().copied()),
    };
    SlotPlan {
        fire: fires.then_some(latest),
        missed: match (missed.first(), last) {
            (Some(&first), Some(last)) => Some(Missed {
                first,
                last,
                count: missed.len(),
                capped,
            }),
            _ => None,
        },
    }
}

/// Starts the runs of pending fires until the server stops.
pub async fn fire_loop(app: Arc<App>) {
    let mut last_prune: Option<tokio::time::Instant> = None;
    loop {
        if let Err(e) = process_fires(&app, OffsetDateTime::now_utc()).await {
            tracing::warn!(error = %e, "starting scheduled runs failed");
        }
        if last_prune.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            last_prune = Some(tokio::time::Instant::now());
            match app.store.prune_fires(KEEP_FIRES).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "pruned old schedule fires"),
                Err(e) => tracing::warn!(error = %e, "pruning schedule fires failed"),
            }
        }
        let _ = tokio::time::timeout(FIRE_POLL, app.schedules_wake.fires.notified()).await;
    }
}

/// Starts the run of every fire due at `now`, one at a time. Returns how
/// many it took.
pub async fn process_fires(app: &App, now: OffsetDateTime) -> Result<usize, kiln_store::Error> {
    let mut n = 0;
    // Each fetch takes a while: move `now` on with it, so later fires'
    // holds, retries and catch-up deadlines aren't counted from the start.
    let started = std::time::Instant::now();
    loop {
        let now = now + started.elapsed();
        let Some(f) = app.store.claim_fire(now, HOLD).await? else {
            return Ok(n);
        };
        n += 1;
        let span =
            tracing::info_span!("fire", id = %f.id, schedule = %f.schedule, project = %f.project);
        process(app, f, now).instrument(span).await?;
    }
}

async fn process(app: &App, f: ClaimedFire, now: OffsetDateTime) -> Result<(), kiln_store::Error> {
    let store = &app.store;
    // Paused after the slot was recorded, while it waited for a retry: no
    // slot fires until the schedule resumes. Run now runs anyway.
    if f.paused && !f.manual {
        store
            .end_fire(f.org, f.id, FireStatus::Skipped, "the schedule was paused")
            .await?;
        return Ok(());
    }
    let deadline = f.scheduled_for + f.catch_up;
    if !f.manual && now > deadline {
        let why = format!(
            "its run didn't start within the catch-up window ({})",
            humantime(f.catch_up)
        );
        store
            .end_fire(f.org, f.id, FireStatus::Failed, &why)
            .await?;
        return Ok(());
    }
    // `skip` while the previous run still holds the group: no run at all,
    // so no commit statuses that would hide the running one's. Admission
    // still supersedes a run that loses a race with this check.
    let group = group_name(&f.project, &f.schedule);
    if f.overlap == Overlap::Skip
        && let Some((project, number, _)) = store.group_holder(f.org, &group).await?
    {
        let why = format!("{project}#{number} is still running (overlap: skip)");
        store
            .end_fire(f.org, f.id, FireStatus::Skipped, &why)
            .await?;
        return Ok(());
    }
    let unless_sha = if f.only_if_changed && !f.manual {
        store.last_scheduled_sha(f.org, f.schedule_id).await?
    } else {
        None
    };
    let default_group = match f.overlap {
        Overlap::Allow => None,
        o => Some((group, o.as_str().to_string())),
    };
    let event = ir::Event {
        r#type: "schedule".into(),
        name: f.schedule.clone(),
        r#ref: f.branch.clone(),
        repository: buffa::MessageField::some(ir::Repository {
            full_name: trigger::full_name(&f.repo_url),
            ..Default::default()
        }),
        actor: buffa::MessageField::some(ir::Actor {
            login: "schedule".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let src = Source {
        repo_url: f.repo_url.clone(),
        event,
        diff: DiffBase::None,
        peel_tag: false,
        origin: Origin::Fire(f.id),
        unless_sha,
        default_group,
    };
    match trigger::start(app, f.org, src).await {
        Ok(Started::Run(run)) => {
            tracing::info!(run = %run, "schedule started a run");
        }
        Ok(Started::Unchanged(why) | Started::NotTriggered(why)) => {
            store
                .end_fire(f.org, f.id, FireStatus::Skipped, &why)
                .await?;
        }
        Err(trigger::Error::AlreadyDone) => {}
        Err(
            e @ (trigger::Error::Invalid(_)
            | trigger::Error::NoPipeline(_)
            | trigger::Error::Pipeline(_)),
        ) => {
            store
                .end_fire(f.org, f.id, FireStatus::Failed, &e.to_string())
                .await?;
        }
        Err(e @ (trigger::Error::Fetch(_) | trigger::Error::Internal(_))) => {
            let why = e.to_string();
            let at = now + backoff(f.attempts);
            let gave_up = if f.manual {
                f.attempts >= MANUAL_ATTEMPTS
            } else {
                at > deadline
            };
            if gave_up {
                tracing::warn!(error = %why, "starting the scheduled run failed; giving up");
                let why = format!("{why} (gave up after {} attempts)", f.attempts);
                store
                    .end_fire(f.org, f.id, FireStatus::Failed, &why)
                    .await?;
            } else {
                tracing::info!(error = %why, retry_at = %at, "starting the scheduled run failed; will retry");
                store.retry_fire(f.org, f.id, at, &why).await?;
            }
        }
    }
    Ok(())
}

/// The run concurrency group a schedule's `overlap` puts its runs in.
pub fn group_name(project: &str, schedule: &str) -> String {
    format!("schedule:{project}:{schedule}")
}

/// How long to wait before attempt `attempts + 1`: 10 s, doubling, at most
/// 10 minutes.
fn backoff(attempts: i32) -> Duration {
    let exp = u32::try_from(attempts.clamp(1, 7) - 1).unwrap_or(0);
    Duration::from_secs(10 * 2u64.pow(exp)).min(Duration::from_secs(600))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const HOUR: Duration = Duration::from_secs(3600);

    fn hourly() -> Spec {
        Spec::parse("0 * * * *", "UTC", "x").unwrap()
    }

    #[test]
    fn one_slot_on_time_fires() {
        let t = datetime!(2026-12-01 01:00 UTC);
        let p = plan_slots(&hourly(), t, t + Duration::from_secs(2), HOUR);
        assert_eq!(
            p,
            SlotPlan {
                fire: Some(t),
                missed: None
            }
        );
        assert_eq!(
            plan_slots(&hourly(), t, t - Duration::from_secs(1), HOUR),
            SlotPlan {
                fire: None,
                missed: None
            }
        );
    }

    #[test]
    fn after_downtime_only_the_latest_fires() {
        let first = datetime!(2026-12-01 01:00 UTC);
        let now = datetime!(2026-12-01 04:10 UTC);
        let p = plan_slots(&hourly(), first, now, HOUR);
        assert_eq!(p.fire, Some(datetime!(2026-12-01 04:00 UTC)));
        let m = p.missed.unwrap();
        assert_eq!(
            (m.first, m.last, m.count, m.capped),
            (first, datetime!(2026-12-01 03:00 UTC), 3, false)
        );
        assert_eq!(
            m.reason(true, HOUR),
            "3 slots (2026-12-01 01:00 UTC to 2026-12-01 03:00 UTC) missed while no server \
             was running; only the latest fires"
        );
    }

    #[test]
    fn outside_the_window_nothing_fires() {
        let first = datetime!(2026-12-01 01:00 UTC);
        let now = datetime!(2026-12-01 02:30 UTC);
        let p = plan_slots(&hourly(), first, now, Duration::from_secs(600));
        assert_eq!(p.fire, None);
        let m = p.missed.unwrap();
        assert_eq!(
            (m.first, m.last, m.count),
            (first, datetime!(2026-12-01 02:00 UTC), 2)
        );
        assert!(
            m.reason(false, Duration::from_secs(600))
                .ends_with("catch-up window (10m) ago")
        );
        // One slot, late.
        let p = plan_slots(
            &hourly(),
            first,
            first + HOUR - Duration::from_secs(1),
            Duration::from_secs(60),
        );
        assert_eq!(
            p.missed.unwrap().reason(false, Duration::from_secs(60)),
            "1 slot (2026-12-01 01:00 UTC) missed while no server was running, all over the \
             catch-up window (1m) ago"
        );
    }

    #[test]
    fn very_long_downtime_still_finds_the_latest() {
        let every_minute = Spec::parse("* * * * *", "UTC", "x").unwrap();
        let first = datetime!(2026-01-01 00:00 UTC);
        let now = datetime!(2026-12-01 00:00:30 UTC);
        let p = plan_slots(&every_minute, first, now, HOUR);
        assert_eq!(p.fire, Some(datetime!(2026-12-01 00:00 UTC)));
        let m = p.missed.unwrap();
        assert!(m.capped && m.count == MAX_SLOTS, "{m:?}");
        assert!(m.reason(true, HOUR).starts_with("over 10000 slots"));
    }

    #[test]
    fn backoff_doubles_up_to_ten_minutes() {
        let secs: Vec<u64> = (1..=9).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(secs, [10, 20, 40, 80, 160, 320, 600, 600, 600]);
    }

    #[test]
    fn durations_read_like_flags() {
        assert_eq!(humantime(HOUR), "1h");
        assert_eq!(humantime(Duration::from_secs(5400)), "90m");
        assert_eq!(humantime(Duration::from_secs(45)), "45s");
    }
}
