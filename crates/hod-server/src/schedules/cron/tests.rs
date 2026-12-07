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
fn day_and_month_names_with_an_h_in_them() {
    // THU and thu name Thursday; they aren't a misplaced H.
    let s = spec("0 9 * * MON-THU", "UTC");
    // 2026-12-03 is a Thursday, 2026-12-04 a Friday.
    assert_eq!(
        s.next_n(datetime!(2026-12-03 10:00 UTC), 2),
        [
            datetime!(2026-12-07 09:00 UTC),
            datetime!(2026-12-08 09:00 UTC)
        ]
    );
    spec("0 9 * * thu", "UTC");
    spec("H 9 * * THU,SAT", "UTC");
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
    assert!(err("H(5-90) * * * *").contains("minute: \"H(5-90)\": the range must be within 0-59"));
    assert!(err("H/0 * * * *").contains("positive"));
    assert!(err("1H * * * *").contains("H must start"));
    assert!(err("0 9 * * MON-H").contains("H must start"));
    assert!(err("0 9 * * 1,5H").contains("H must start"));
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
fn fixed_lists_fire_once_when_clocks_fall_back() {
    // A list of fixed times is fixed-time too: 02:30 fires at the first
    // of the two, as a single time does (Vixie cron).
    let fold = spec("30 2,14 * * *", "Europe/Berlin");
    assert_eq!(
        fold.next_n(datetime!(2026-10-24 20:00 UTC), 2),
        [
            datetime!(2026-10-25 00:30 UTC),
            datetime!(2026-10-25 13:30 UTC)
        ]
    );
    // A step is an interval: it runs in both passes of the repeated hour.
    let every = spec("*/30 * * * *", "Europe/Berlin");
    assert_eq!(
        every.next_n(datetime!(2026-10-25 00:00 UTC), 4),
        [
            datetime!(2026-10-25 00:30 UTC),
            datetime!(2026-10-25 01:00 UTC),
            datetime!(2026-10-25 01:30 UTC),
            datetime!(2026-10-25 02:00 UTC)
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

#[test]
fn first_at_or_after_a_slot_or_not() {
    let s = spec("0 3 * * *", "UTC");
    let slot = datetime!(2026-12-01 03:00 UTC);
    assert_eq!(s.first_at_or_after(slot), Some(slot));
    // A parking time is not a slot: the next real one.
    assert_eq!(
        s.first_at_or_after(datetime!(2026-12-01 14:27 UTC)),
        Some(datetime!(2026-12-02 03:00 UTC))
    );
    assert_eq!(
        s.first_at_or_after(datetime!(2026-12-01 03:00:00.5 UTC)),
        Some(datetime!(2026-12-02 03:00 UTC))
    );
}
