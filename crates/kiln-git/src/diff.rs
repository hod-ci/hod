//! Which files a commit changed: `event.changed_files`, for the server's
//! runs and `kiln plan` alike (docs/design/forges.md, "Changed files").

use crate::Error;

/// The files that differ between two trees, sorted: files, not
/// directories.
///
/// A file moved with its content unchanged counts once, under its new
/// path. Renames are matched by object id only, as `git diff -M100%`, so
/// no file content is read: the server fetches pipelines without blobs.
/// A file moved and edited counts as a deletion and an addition, under
/// both paths, and so does a moved empty file, as git leaves those out of
/// rename detection too.
pub fn changed_files(
    repo: &gix::Repository,
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
) -> Result<Vec<String>, Error> {
    let exact = gix::diff::Rewrites {
        copies: None,
        percentage: None,
        ..Default::default()
    };
    let changes = repo
        .diff_tree_to_tree(
            old,
            new,
            gix::diff::Options::default().with_rewrites(Some(exact)),
        )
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
