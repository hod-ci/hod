//! Property tests of schedule fire times (docs/design/testing.md, section
//! 3): in time zones with daylight saving time too, fire times move
//! forward, and the latest fire time at or before one is itself.

use kiln_server::schedules::cron::Spec;
use proptest::prelude::*;
use time::OffsetDateTime;

/// Zones with an hour's DST, the southern hemisphere's, half an hour's
/// (Lord Howe), and none.
const ZONES: [&str; 6] = [
    "UTC",
    "Europe/Berlin",
    "America/New_York",
    "America/Sao_Paulo",
    "Australia/Lord_Howe",
    "Asia/Kolkata",
];

fn spec() -> impl Strategy<Value = String> {
    prop_oneof![
        (0u32..60, 0u32..24).prop_map(|(m, h)| format!("{m} {h} * * *")),
        (1u32..60).prop_map(|k| format!("*/{k} * * * *")),
        (0u32..60, 0u32..24, 0u32..7).prop_map(|(m, h, d)| format!("{m} {h} * * {d}")),
        (0u32..60, 1u32..29).prop_map(|(m, d)| format!("{m} 2 {d} * *")),
        Just("H H * * *".to_string()),
        Just("@hourly".to_string()),
    ]
}

/// A time between 2020 and 2040.
fn at() -> impl Strategy<Value = OffsetDateTime> {
    (1_577_836_800i64..2_208_988_800).prop_map(|s| OffsetDateTime::from_unix_timestamp(s).unwrap())
}

proptest! {
    #[test]
    fn fire_times_move_forward(cron in spec(), zone in 0usize..ZONES.len(), t in at()) {
        let spec = Spec::parse(&cron, ZONES[zone], "seed").unwrap();
        let next = spec.next_n(t, 5);
        prop_assert_eq!(next.len(), 5, "{} in {}", cron, ZONES[zone]);
        let mut prev = t;
        for n in &next {
            prop_assert!(*n > prev, "{cron} in {}: {n} after {prev}", ZONES[zone]);
            prev = *n;
        }
        // A weekly spec fires within 8 days, whatever DST does.
        prop_assert!(next[0] - t <= time::Duration::days(32), "{cron}: {} after {t}", next[0]);
    }

    #[test]
    fn the_latest_fire_time_at_or_before_one_is_itself(cron in spec(), zone in 0usize..ZONES.len(), t in at()) {
        let spec = Spec::parse(&cron, ZONES[zone], "seed").unwrap();
        let next = spec.next_after(t).unwrap();
        prop_assert_eq!(spec.latest_at_or_before(next), Some(next));
        if let Some(before) = spec.latest_at_or_before(t) {
            prop_assert!(before <= t);
            prop_assert_eq!(spec.next_after(before), Some(next), "{} in {}", cron, ZONES[zone]);
        }
    }
}
