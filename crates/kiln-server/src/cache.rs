//! The step and dependency caches on the server (runner-protocol.md,
//! section 8): which scopes a job may read and write, picked from its stored
//! run and never from a branch name alone.

use kiln_pipeline::ir;

/// A job's access to the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// No cache at all, and why.
    Off(&'static str),
    /// Reads `read` in order, and writes only `write`.
    On {
        /// The one scope it may write.
        write: String,
        /// The scopes it reads, its own first.
        read: Vec<String>,
    },
}

/// The cache access of a job in a run with `trigger` and `git_ref`, whose
/// event is `event`, in a project whose default branch is `default_branch`.
///
/// - Tag runs, and triggers not listed here, get none: releases are built
///   from scratch, and a new trigger has no cache until it's given a rule.
/// - A pull request writes `refs/pull/<number>` whatever its head branch is
///   called, and reads the default branch's scope after its own.
/// - Any other run on `refs/heads/<b>` writes that scope, and also reads the
///   default branch's. Only these runs on the default branch write its
///   scope.
pub fn access(trigger: &str, git_ref: &str, event: &ir::Event, default_branch: &str) -> Access {
    if trigger == "tag" || git_ref.starts_with("refs/tags/") {
        return Access::Off("tag runs don't use the cache");
    }
    let default = format!("refs/heads/{default_branch}");
    let own = match trigger {
        "pull_request" => match event.pull_request.as_option() {
            Some(pr) if pr.number > 0 => format!("refs/pull/{}", pr.number),
            _ => return Access::Off("the pull request has no number"),
        },
        "push" | "manual" => {
            if !git_ref.starts_with("refs/heads/") || default_branch.is_empty() {
                return Access::Off("the run isn't on a branch");
            }
            git_ref.to_string()
        }
        _ => return Access::Off("this trigger doesn't use the cache"),
    };
    let mut read = vec![own.clone()];
    if own != default && !default_branch.is_empty() {
        read.push(default);
    }
    Access::On { write: own, read }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buffa::MessageField;

    fn pr(number: i64, head: &str, fork: bool) -> ir::Event {
        ir::Event {
            r#type: "pull_request".into(),
            pull_request: MessageField::some(ir::PullRequest {
                number,
                head_branch: head.into(),
                base_branch: "main".into(),
                from_fork: fork,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on(write: &str, read: &[&str]) -> Access {
        Access::On {
            write: write.into(),
            read: read.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn the_default_branch_reads_and_writes_its_own_scope() {
        let e = ir::Event::default();
        let a = access("push", "refs/heads/main", &e, "main");
        assert_eq!(a, on("refs/heads/main", &["refs/heads/main"]));
        let a = access("manual", "refs/heads/main", &e, "main");
        assert_eq!(a, on("refs/heads/main", &["refs/heads/main"]));
    }

    #[test]
    fn other_branches_write_their_own_and_read_the_default() {
        let e = ir::Event::default();
        let a = access("push", "refs/heads/feature/x", &e, "main");
        assert_eq!(
            a,
            on(
                "refs/heads/feature/x",
                &["refs/heads/feature/x", "refs/heads/main"]
            )
        );
    }

    #[test]
    fn a_pull_request_never_writes_the_default_branch() {
        for fork in [false, true] {
            // Its head branch is called main, from a fork or not.
            let a = access(
                "pull_request",
                "refs/pull/7/head",
                &pr(7, "main", fork),
                "main",
            );
            assert_eq!(a, on("refs/pull/7", &["refs/pull/7", "refs/heads/main"]));
        }
        let a = access(
            "pull_request",
            "refs/heads/main",
            &pr(7, "main", true),
            "main",
        );
        assert_eq!(a, on("refs/pull/7", &["refs/pull/7", "refs/heads/main"]));
    }

    #[test]
    fn tags_and_unknown_triggers_get_no_cache() {
        let e = ir::Event::default();
        assert!(matches!(
            access("tag", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("manual", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("push", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("schedule", "refs/heads/main", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(access("push", "", &e, "main"), Access::Off(_)));
        let no_number = pr(0, "x", false);
        assert!(matches!(
            access("pull_request", "refs/pull/0/head", &no_number, "main"),
            Access::Off(_)
        ));
    }
}
