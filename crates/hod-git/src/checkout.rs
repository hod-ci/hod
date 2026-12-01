//! Checking out a fetched commit into a new repository's work tree, and
//! naming its origin, so a job's own git sees an ordinary clone.

use gix::ObjectId;

use crate::{Error, Interrupt};

/// Points `HEAD` at `commit`, detached, and writes its tree to the work tree
/// and the index, as `git checkout --detach` does in a new repository.
pub fn checkout_detached(
    repo: &gix::Repository,
    commit: ObjectId,
    interrupt: &Interrupt,
) -> Result<(), Error> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| Error::Git("the repository has no work tree".into()))?
        .to_path_buf();
    let tree = repo
        .find_object(commit)
        .map_err(|e| Error::git(&e))?
        .peel_to_commit()
        .map_err(|e| Error::git_in(format_args!("{commit} is not a commit"), &e))?
        .tree_id()
        .map_err(|e| Error::git(&e))?
        .detach();
    let mut index = repo
        .index_from_tree(&tree)
        .map_err(|e| Error::git_in(format_args!("reading tree {tree}"), &e))?;
    let mut opts = repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
        .map_err(|e| Error::git(&e))?;
    opts.destination_is_initially_empty = true;
    let objects = repo
        .objects
        .clone()
        .into_arc()
        .map_err(|e| Error::git(&e))?;
    gix::worktree::state::checkout(
        &mut index,
        &workdir,
        objects,
        &gix::progress::Discard,
        &gix::progress::Discard,
        interrupt.flag(),
        opts,
    )
    .map_err(|e| Error::git(&e))?;
    if interrupt.timed_out() {
        return Err(Error::TimedOut);
    }
    index
        .write(Default::default(), Default::default())
        .map_err(|e| Error::git_in("writing the index", &e))?;
    // A detached HEAD is the commit's id in the file. Through gix's ref
    // transactions it would need a committer for the reflog, which a
    // repository with no config has none of; git writes no reflog here
    // either way that a job would miss.
    let head = repo.git_dir().join("HEAD");
    std::fs::write(&head, format!("{commit}\n")).map_err(|e| Error::io(&head, e))?;
    Ok(())
}

/// Adds `origin` with `url` and git's default fetch refspec to the
/// repository's own config file, as `git remote add origin <url>` does.
pub fn add_origin(repo: &gix::Repository, url: &str) -> Result<(), Error> {
    let path = repo.git_dir().join("config");
    let mut config =
        gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
            .map_err(|e| Error::git_in(path.display(), &e))?;
    let mut section = config
        .new_section("remote", Some("origin".into()))
        .map_err(|e| Error::git(&e))?;
    section
        .push("url", Some(url.into()))
        .map_err(|e| Error::git(&e))?;
    section
        .push("fetch", Some("+refs/heads/*:refs/remotes/origin/*".into()))
        .map_err(|e| Error::git(&e))?;
    let mut out = Vec::new();
    config.write_to(&mut out).map_err(|e| Error::io(&path, e))?;
    std::fs::write(&path, out).map_err(|e| Error::io(&path, e))
}
