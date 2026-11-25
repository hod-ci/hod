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
