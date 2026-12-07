//! Processes the kernel's OOM killer killed in a job's containers
//! ([`crate::JobEnv::oom_kills`]).
//!
//! On cgroup v2, a container's cgroup has `memory.events`, whose
//! `oom_kill` counts the processes in it (and in the cgroups below it, such
//! as the containers a job's Docker daemon starts) killed by any OOM killer:
//! the machine-wide one, when the machine runs out of memory, as well as a
//! memory limit's. Its `oom` counts the times a limit was reached, so
//! `oom_kill` rising alone means the machine (or a cgroup above the
//! container) ran out.
//!
//! The runner may not see the host's cgroups (it runs in a container, or
//! Docker is remote or rootless), so the counters are read from inside the
//! container with `docker exec`. Under Docker's default private cgroup
//! namespace, the container's own cgroup is the namespace's root, though
//! `docker exec` may land below it: dind's entrypoint moves its processes
//! to `/init`, so the root can hold the containers' cgroups. With
//! `cgroupns=host`, `/proc/self/cgroup` names the full path, and the
//! container's cgroup is the one named after its ID (`docker-<id>.scope`,
//! `docker/<id>`). A container without `sh` (a scratch service image) is asked through
//! Docker's `State.OOMKilled` instead, which containerd sets when the same
//! counter rises; it only says whether anything was killed. cgroup v1 isn't
//! read: nothing is reported there.

use std::collections::HashMap;

use super::Docker;
use crate::{OomKill, OomPlace};

/// Prints the `oom` and `oom_kill` lines of the `memory.events` of the
/// container whose full ID is `$1`, with `sh` builtins only: the cgroup in
/// `/proc/self/cgroup` named after the ID, else the namespace's root.
/// Prints `v1` where `/sys/fs/cgroup` isn't a cgroup v2 mount (cgroup v1 or
/// hybrid), and exits 3 without a cgroup v2 entry.
const PROBE: &str = r#"p=; [ -e /sys/fs/cgroup/cgroup.controllers ] || { echo v1; exit 0; }; while IFS= read -r l; do case $l in 0::*) p=${l#0::};; esac; done </proc/self/cgroup; [ -n "$p" ] || exit 3; case $p in *"$1"*) r=${p#*"$1"}; p=${p%%"$1"*}$1${r%%/*};; *) p=;; esac; while read -r k v; do case $k in oom|oom_kill) echo "$k $v";; esac; done <"/sys/fs/cgroup$p/memory.events""#;

/// A container's counters, as last read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Events {
    /// Times a memory limit was reached (`oom`).
    oom: u64,
    /// Processes killed (`oom_kill`).
    oom_kill: u64,
    /// Read from `State.OOMKilled`: `oom_kill` is 1 if anything was killed,
    /// and `oom` 1 if the container has a memory limit too.
    flag: bool,
}

/// `memory.events` lines, as [`PROBE`] prints them: `None` without an
/// `oom_kill` line.
fn parse(out: &str) -> Option<Events> {
    let mut events = Events::default();
    let mut kills = None;
    for line in out.lines() {
        match line.split_once(' ') {
            Some(("oom", n)) => events.oom = n.trim().parse().ok()?,
            Some(("oom_kill", n)) => kills = Some(n.trim().parse().ok()?),
            _ => {}
        }
    }
    events.oom_kill = kills?;
    Some(events)
}

/// The counters of each of a job's containers, as last reported.
#[derive(Debug, Default)]
pub(super) struct Watch {
    seen: HashMap<String, Events>,
}

impl Watch {
    /// The processes killed in `container` since the last call for it, if
    /// any: `None` when none were, or its counters can't be read.
    pub(super) fn check(
        &mut self,
        docker: &Docker,
        container: &str,
        place: OomPlace,
    ) -> Option<OomKill> {
        let now = docker.memory_events(container)?;
        // Counters start at 0 with the container's cgroup.
        let before = self
            .seen
            .insert(container.to_string(), now)
            .unwrap_or_default();
        let processes = now.oom_kill.saturating_sub(before.oom_kill);
        (processes > 0).then_some(OomKill {
            place,
            processes,
            at_least: now.flag,
            limit: now.oom > before.oom,
        })
    }
}

impl Docker {
    /// `container`'s OOM counters: from its cgroup, else from Docker's flag.
    fn memory_events(&self, container: &str) -> Option<Events> {
        let out = self
            .output(&[
                "inspect",
                "--format",
                "{{.Id}} {{.State.OOMKilled}} {{.HostConfig.Memory}}",
                container,
            ])
            .ok()?;
        let mut fields = out.split_whitespace();
        let (id, killed, memory) = (fields.next()?, fields.next()?, fields.next()?);
        let probed = self
            .output(&[
                "exec", "--user", "0", container, "sh", "-c", PROBE, "probe", id,
            ])
            .ok();
        // cgroup v1 isn't read, nor is Docker's flag there.
        if probed.as_deref() == Some("v1") {
            return None;
        }
        probed.and_then(|out| parse(&out)).or_else(|| {
            let killed = killed == "true";
            Some(Events {
                oom: u64::from(killed && memory != "0"),
                oom_kill: u64::from(killed),
                flag: true,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_events_lines_parse() {
        assert_eq!(
            parse("oom 2\noom_kill 3\n"),
            Some(Events {
                oom: 2,
                oom_kill: 3,
                flag: false
            })
        );
        assert_eq!(
            parse("oom_kill 1").map(|e| (e.oom, e.oom_kill)),
            Some((0, 1))
        );
        assert_eq!(parse(""), None, "no cgroup v2 counters");
        assert_eq!(parse("oom x\noom_kill 1"), None);
    }
}
