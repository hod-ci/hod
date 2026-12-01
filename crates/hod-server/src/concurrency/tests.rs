use super::*;
use sqlx::types::time::OffsetDateTime;

/// A member: `state` is `holds`, `waits`, `ready` (not joined yet) or
/// `cancelling` (holds, being cancelled).
fn member(number: i64, policy: &str, state: &str) -> Member {
    Member {
        kind: MemberKind::Run,
        run: Uuid::from_u128(number as u128),
        number,
        project: "web".into(),
        job: String::new(),
        policy: policy.into(),
        joined_at: (state != "ready")
            .then(|| OffsetDateTime::UNIX_EPOCH + Duration::from_secs(number as u64)),
        admitted: matches!(state, "holds" | "cancelling"),
        cancelled: state == "cancelling",
    }
}

fn show(members: &[Member]) -> Vec<String> {
    decide(members)
        .into_iter()
        .map(|a| match a {
            Action::Admit(i) => format!("admit #{}", members[i].number),
            Action::Supersede { member, why } => {
                format!("cancel #{}: {why}", members[member].number)
            }
        })
        .collect()
}

#[test]
fn buffer_all_admits_in_order_once_the_group_is_free() {
    let m = [
        member(1, "buffer_all", "holds"),
        member(2, "buffer_all", "waits"),
        member(3, "buffer_all", "waits"),
    ];
    assert!(show(&m).is_empty());
    assert_eq!(show(&m[1..]), ["admit #2"]);
}

#[test]
fn buffer_one_keeps_only_the_newest_waiting_member() {
    let m = [
        member(1, "buffer_all", "holds"),
        member(2, "buffer_all", "waits"),
        member(3, "buffer_one", "waits"),
    ];
    assert_eq!(show(&m), ["cancel #2: superseded by run #3"]);
}

#[test]
fn cancel_other_cancels_everything_ahead_then_waits_for_it_to_end() {
    let m = [
        member(1, "buffer_all", "holds"),
        member(2, "buffer_all", "waits"),
        member(3, "cancel_other", "waits"),
    ];
    assert_eq!(
        show(&m),
        [
            "cancel #1: superseded by run #3",
            "cancel #2: superseded by run #3"
        ]
    );
    // Once #1 is being cancelled, it still holds the group.
    let m = [
        member(1, "buffer_all", "cancelling"),
        member(3, "cancel_other", "waits"),
    ];
    assert!(show(&m).is_empty());
    assert_eq!(show(&m[1..]), ["admit #3"]);
}

#[test]
fn skip_drops_a_member_that_finds_the_group_busy() {
    let m = [member(1, "skip", "holds"), member(2, "skip", "waits")];
    assert_eq!(show(&m), ["cancel #2: skipped: run #1 holds the group"]);
    assert_eq!(show(&m[1..]), ["admit #2"]);
}

#[test]
fn members_of_one_run_queue_whatever_the_policy() {
    let mut a = member(1, "cancel_other", "holds");
    let mut b = member(1, "cancel_other", "waits");
    a.kind = MemberKind::Job(Uuid::from_u128(10));
    b.kind = MemberKind::Job(Uuid::from_u128(11));
    a.job = "deploy (a)".into();
    b.job = "deploy (b)".into();
    assert!(show(&[a.clone(), b.clone()]).is_empty());
    let mut c = member(2, "cancel_other", "waits");
    c.project = "api".into();
    assert_eq!(
        show(&[a, b, c]),
        [
            "cancel #1: superseded by api run #2",
            "cancel #1: superseded by api run #2"
        ]
    );
}

#[test]
fn members_not_ready_yet_are_left_alone() {
    let m = [
        member(1, "buffer_all", "ready"),
        member(2, "cancel_other", "waits"),
    ];
    assert_eq!(show(&m), ["admit #2"]);
}
