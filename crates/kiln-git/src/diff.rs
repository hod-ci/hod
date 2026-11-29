//! Which files a commit changed: `event.changed_files`, for the server's
//! runs and `kiln plan` alike (docs/design/forges.md, "Changed files").

use crate::Error;

/// The files that differ between two trees, sorted: files, not
/// directories, as `git diff-tree -r --no-renames --name-only`.
pub fn changed_files(
    repo: &gix::Repository,
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
) -> Result<Vec<String>, Error> {
    let changes = repo
        .diff_tree_to_tree(old, new, gix::diff::Options::default())
        .map_err(|e| Error::git_in("diffing trees", &e))?;
    let mut files: Vec<String> = changes
        .iter()
        .filter(|c| !c.entry_mode().is_tree())
        .map(|c| c.location().to_string())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}
