//! The developer's own checkout, for the `kiln` CLI and `kiln local run` (KIL-100).
//!
//! The opposite of the rest of this crate: these are repositories the user
//! works in, so they are opened as git opens them, with the system, user and
//! repository config (`user.name`, remotes, `insteadOf`, excludes files) and
//! the environment's `GIT_DIR`, `GIT_WORK_TREE` and `GIT_CEILING_DIRECTORIES`,
//! so kiln behaves the same when a git hook runs it. Never use this for a
//! repository whose URL or contents come from someone else.

use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;

/// A git checkout on this machine.
pub struct Local {
    repo: gix::Repository,
}

impl Local {
    /// The repository `dir` is in, searching upwards as git does; `None`
    /// outside one, or if it can't be opened (git would fail too).
    pub fn discover(dir: &Path) -> Option<Local> {
        let repo = gix::ThreadSafeRepository::discover_with_environment_overrides(dir).ok()?;
        Some(Local {
            repo: repo.to_thread_local(),
        })
    }

    /// The repository, for what this type doesn't cover.
    pub fn repo(&self) -> &gix::Repository {
        &self.repo
    }

    /// Whether `dir` is inside the git directory rather than the work tree
    /// (`git rev-parse --is-inside-work-tree` is false there).
    pub fn is_in_git_dir(&self, dir: &Path) -> bool {
        let Ok(dir) = dir.canonicalize() else {
            return false;
        };
        self.repo
            .git_dir()
            .canonicalize()
            .is_ok_and(|git| dir.starts_with(git))
    }

    /// The top of the work tree (`git rev-parse --show-toplevel`); `None`
    /// for a bare repository.
    pub fn toplevel(&self) -> Option<PathBuf> {
        let dir = self.repo.workdir()?;
        Some(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()))
    }

    /// HEAD's full SHA, if there is a commit.
    pub fn head(&self) -> Option<String> {
        self.repo.head_id().ok().map(|id| id.to_string())
    }

    /// The branch HEAD is on (`git symbolic-ref --short HEAD`); `None` when
    /// detached.
    pub fn branch(&self) -> Option<String> {
        let name = self.repo.head_name().ok()??;
        Some(name.shorten().to_string())
    }

    /// The upstream of the current branch without its remote (`@{u}`, so
    /// `origin/feature/x` is `feature/x`).
    pub fn upstream_branch(&self) -> Option<String> {
        let head = self.repo.head_name().ok()??;
        let up = self
            .repo
            .branch_remote_tracking_ref_name(head.as_ref(), gix::remote::Direction::Fetch)?
            .ok()?;
        // As `@{u}`: only a tracking branch this clone has (not one pruned
        // since).
        self.repo.find_reference(up.as_ref()).ok()?;
        let short = up.shorten().to_str().ok()?;
        short.split_once('/').map(|(_, name)| name.to_string())
    }

    /// The names of the remotes (`git remote`), sorted.
    pub fn remote_names(&self) -> Vec<String> {
        self.repo
            .remote_names()
            .iter()
            .map(|n| n.to_string())
            .collect()
    }

    /// The fetch URL of the remote `name` (`git remote get-url`).
    pub fn remote_url(&self, name: &str) -> Option<String> {
        let remote = self.repo.find_remote(name).ok()?;
        let url = remote.url(gix::remote::Direction::Fetch)?;
        Some(url.to_bstring().to_string())
    }

    /// `user.name` from the config.
    pub fn user_name(&self) -> Option<String> {
        let name = self.repo.config_snapshot().string("user.name")?;
        Some(name.to_string())
    }

    /// `user.name` from the system and user config and the environment,
    /// outside any repository (`git config user.name` there).
    pub fn global_user_name() -> Option<String> {
        let mut config = gix::config::File::from_globals().ok()?;
        if let Ok(env) = gix::config::File::from_environment_overrides() {
            let _ = config.append(env);
        }
        let name = config.string("user.name")?;
        Some(name.to_string())
    }

    /// The default branch of `origin`, as this clone last saw it
    /// (`refs/remotes/origin/HEAD`).
    pub fn origin_default_branch(&self) -> Option<String> {
        let r = self.repo.find_reference("refs/remotes/origin/HEAD").ok()?;
        let target = r.target();
        let name = target.try_name()?.as_bstr().to_str().ok()?;
        name.strip_prefix("refs/remotes/origin/").map(String::from)
    }

    /// Whether HEAD is on a remote branch as far as this clone knows
    /// (`git rev-list HEAD --not --remotes` is empty). False when unsure.
    pub fn head_is_pushed(&self) -> bool {
        let Ok(head) = self.repo.head_id() else {
            return false;
        };
        let Ok(refs) = self.repo.references() else {
            return false;
        };
        let Ok(remotes) = refs.remote_branches() else {
            return false;
        };
        let hidden: Vec<gix::ObjectId> = remotes
            .filter_map(|r| r.ok()?.peel_to_id().ok().map(gix::Id::detach))
            .collect();
        if hidden.is_empty() {
            return false;
        }
        match self.repo.rev_walk([head]).with_hidden(hidden).all() {
            Ok(mut walk) => walk.next().is_none(),
            Err(_) => false,
        }
    }

    /// The best common ancestor of HEAD and `rev` (a branch, tag or SHA),
    /// as `git merge-base HEAD <rev>`.
    pub fn merge_base(&self, rev: &str) -> Option<gix::ObjectId> {
        let head = self.repo.head_id().ok()?;
        let other = self.repo.rev_parse_single(rev).ok()?;
        let other = other.object().ok()?.peel_to_commit().ok()?.id;
        self.repo.merge_base(head, other).ok()?.map(gix::Id::detach)
    }

    /// The files HEAD changed since it left `base`: the diff from their
    /// merge base, as `git diff base...HEAD` ([`crate::changed_files`]).
    pub fn changed_since(&self, base: &str) -> Option<Vec<String>> {
        let from = self.merge_base(base)?;
        let from = self.repo.find_commit(from).ok()?.tree().ok()?;
        let to = self.repo.head_commit().ok()?.tree().ok()?;
        crate::changed_files(&self.repo, &from, &to).ok()
    }

    /// Whether git ignores `path`, a file or directory in the work tree that
    /// needn't exist yet, as `git check-ignore` with and without a trailing
    /// `/`. Tracked paths are never ignored, and neither is a directory
    /// with tracked files in it: their contents aren't the user's to lose.
    pub fn is_ignored(&self, path: &Path) -> bool {
        let Some(top) = self.toplevel() else {
            return false;
        };
        let Ok(rel) = path.strip_prefix(&top) else {
            return false;
        };
        let Some(rel_str) = rel.to_str().filter(|s| !s.is_empty()) else {
            return false;
        };
        let Ok(index) = self.repo.index_or_empty() else {
            return false;
        };
        let dir_prefix = format!("{rel_str}/");
        let tracked = index.entries().iter().any(|e| {
            let p = e.path(&index);
            p == rel_str.as_bytes() || p.starts_with(dir_prefix.as_bytes())
        });
        if tracked {
            return false;
        }
        let Ok(mut excludes) = self.repo.excludes(
            &index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        ) else {
            return false;
        };
        [None, Some(gix::index::entry::Mode::DIR)]
            .into_iter()
            .any(|mode| excludes.at_path(rel, mode).is_ok_and(|p| p.is_excluded()))
    }
}
