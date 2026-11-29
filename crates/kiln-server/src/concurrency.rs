//! Concurrency group admission (docs/design/pipeline-format.md, section 12;
//! server-state.md, section 4). A run or a job in a group joins it when it
//! is ready and waits until admission admits it; it holds the group until
//! it ends. Admission is the only place that admits or supersedes members.
//!
//! Each pass runs in its own transaction: it takes the group's advisory
//! lock, then locks the runs it changes, in ID order. [`crate::advance`]
//! never takes a group's lock, and admission always takes it before any
//! run's, so the two never wait on each other in a cycle. A group's
//! occupancy only grows under its lock (here) and may shrink anywhere, so
//! the one-at-a-time rule holds with several servers.

use kiln_api::Chain;
use std::sync::Arc;
use std::time::Duration;

use kiln_api::ReasonCode;
use kiln_pipeline::concurrency::Policy;
use kiln_store::concurrency::{Member, MemberKind};
use kiln_store::{Ending, OrgId, Store};
use uuid::Uuid;

use crate::App;
use crate::advance::{Error, advance};

/// How often admission looks at every group with waiting members, in case
/// an announcement was missed.
const SWEEP: Duration = Duration::from_secs(5);

/// Admits group members until the server stops: woken by announcements on
/// `kiln_groups`, and every few seconds.
pub async fn admit_loop(app: Arc<App>) {
    loop {
        if let Err(e) = admit_waiting(&app.store).await {
            tracing::warn!(error = %Chain(&e), "admitting concurrency group members failed");
        }
        app.clock.wait(SWEEP, &app.groups_wake).await;
    }
}

/// Runs an admission pass for every group with waiting members, across
/// orgs. Returns how many groups it looked at. A group whose pass fails is
/// logged and left for the next sweep, so it doesn't hold up the groups
/// after it; the first error is returned only if every pass failed (the
/// database is likely down).
pub async fn admit_waiting(store: &Store) -> Result<usize, Error> {
    let groups = store.waiting_groups(1000).await?;
    let mut first_error = None;
    let mut failed = 0;
    for (org, group) in &groups {
        if let Err(e) = admit(store, *org, group).await {
            tracing::warn!(%org, group = %group, error = %Chain(&e), "admitting a concurrency group's members failed");
            failed += 1;
            first_error.get_or_insert(e);
        }
    }
    match first_error {
        Some(e) if failed == groups.len() => Err(e),
        _ => Ok(groups.len()),
    }
}

/// One admission pass over group `name`: supersede what the waiting
/// members' policies say, then admit the next member if nothing holds the
/// group.
pub async fn admit(store: &Store, org: OrgId, name: &str) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    tx.lock_group(name).await?;
    let members = tx.group_members(name).await?;
    let actions = decide(&members);
    if actions.is_empty() {
        return Ok(());
    }
    let mut runs: Vec<Uuid> = actions.iter().map(|a| members[a.member()].run).collect();
    runs.sort();
    runs.dedup();
    for run in runs {
        let Some(mut locked) = tx.lock_run(run).await? else {
            continue;
        };
        for a in actions.iter().filter(|a| members[a.member()].run == run) {
            let m = &members[a.member()];
            match (a, m.kind) {
                (Action::Admit(_), MemberKind::Run) => {
                    tx.admit_run(run).await?;
                    locked.group_admitted = true;
                }
                (Action::Admit(_), MemberKind::Job(job)) => tx.admit_job(job).await?,
                (Action::Supersede { why, .. }, MemberKind::Run) => {
                    let end = Ending::new(ReasonCode::Superseded, why);
                    tx.mark_cancelled(run, &end).await?;
                    if !locked.cancelled {
                        locked.cancelled = true;
                        locked.cancel = end;
                    }
                }
                (Action::Supersede { why, .. }, MemberKind::Job(job)) => {
                    tx.supersede_job(job, &Ending::new(ReasonCode::Superseded, why))
                        .await?
                }
            }
        }
        advance(&mut tx, run, &locked).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What admission does to a member (an index into the members).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    /// Admit it: it now holds the group.
    Admit(usize),
    /// Cancel it, with this reason.
    Supersede { member: usize, why: String },
}

impl Action {
    fn member(&self) -> usize {
        match self {
            Action::Admit(m) | Action::Supersede { member: m, .. } => *m,
        }
    }
}

/// What to do with a group's members (in the order they joined): each
/// waiting member's policy, in turn, supersedes the members ahead of it it
/// may; then, if nothing holds the group, the first member still waiting is
/// admitted. A member being cancelled holds the group until it has ended.
/// Members of one run never supersede each other: they queue.
fn decide(members: &[Member]) -> Vec<Action> {
    let holds = |m: &Member| m.admitted;
    let waits = |m: &Member| !m.admitted && m.joined_at.is_some() && !m.cancelled;
    let mut gone = vec![false; members.len()];
    let mut actions = Vec::new();
    let mut supersede = |i: usize, why: String, gone: &mut Vec<bool>| {
        if !gone[i] {
            gone[i] = true;
            if !members[i].cancelled {
                actions.push(Action::Supersede { member: i, why });
            }
        }
    };
    for (w, m) in members.iter().enumerate() {
        if !waits(m) || gone[w] {
            continue;
        }
        let policy = Policy::parse(&m.policy).unwrap_or(Policy::BufferAll);
        // Members ahead of it: those holding the group, and those that
        // joined before it and still wait.
        let ahead: Vec<usize> = (0..members.len())
            .filter(|&i| i != w && !gone[i] && members[i].run != m.run)
            .filter(|&i| holds(&members[i]) || (i < w && waits(&members[i])))
            .collect();
        match policy {
            Policy::BufferAll => {}
            Policy::BufferOne => {
                for i in ahead.into_iter().filter(|&i| !holds(&members[i])) {
                    supersede(
                        i,
                        format!("superseded by {}", name(m, &members[i])),
                        &mut gone,
                    );
                }
            }
            Policy::CancelOther => {
                for i in ahead {
                    supersede(
                        i,
                        format!("superseded by {}", name(m, &members[i])),
                        &mut gone,
                    );
                }
            }
            Policy::Skip => {
                if let Some(&i) = ahead.first() {
                    let why = format!("skipped: {} holds the group", name(&members[i], m));
                    supersede(w, why, &mut gone);
                }
            }
        }
    }
    // A holder superseded just now holds the group until it has ended.
    let held = members.iter().any(holds);
    if !held && let Some(first) = (0..members.len()).find(|&i| !gone[i] && waits(&members[i])) {
        actions.push(Action::Admit(first));
    }
    actions
}

/// How `m` is named in a reason given to `other`: its run, with its project
/// when the two differ, and its job when it is one.
fn name(m: &Member, other: &Member) -> String {
    let run = if m.project == other.project {
        format!("run #{}", m.number)
    } else {
        format!("{} run #{}", m.project, m.number)
    };
    match m.kind {
        MemberKind::Run => run,
        MemberKind::Job(_) => format!("{} in {run}", m.job),
    }
}

#[cfg(test)]
#[allow(clippy::cast_sign_loss)]
mod tests;
