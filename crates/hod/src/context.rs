//! What the CLI works out from the git checkout it runs in, as gh does
//! (design/cli.md, phase A): the project from the `origin` remote, the
//! branch and the commit. A command that needs a run and isn't given one
//! takes the newest run on this branch, or, outside a checkout, asks with a
//! picker on a terminal. Piped, it never prompts: it says what to pass.

use std::io::IsTerminal;
use std::time::{Duration, Instant};

use hod_api::{ProjectList, Run, RunPage};
use time::OffsetDateTime;

use crate::Result;
use crate::api::Api;

/// A run, as `<project>#<number>`.
pub(crate) type RunRef = (String, i64);

/// The git checkout the CLI runs in.
#[derive(Debug, Clone)]
pub(crate) struct Checkout {
    /// The remote's name and URL: `origin`, else the only remote.
    pub(crate) remote: Option<(String, String)>,
    /// The branch the server knows this one as: the upstream's name when it
    /// has one, else the local name; `None` on a detached HEAD.
    pub(crate) branch: Option<String>,
    /// HEAD's full SHA, if there is a commit.
    pub(crate) head: Option<String>,
    /// The top of the work tree.
    pub(crate) top: std::path::PathBuf,
}

impl Checkout {
    /// The checkout in the current directory, or `None` outside one.
    pub(crate) fn here() -> Result<Option<Checkout>> {
        let here = std::path::Path::new(".");
        let Some(local) = hod_git::Local::discover(here) else {
            return Ok(None);
        };
        if local.is_in_git_dir(here) {
            return Ok(None);
        }
        let Some(top) = local.toplevel() else {
            return Ok(None);
        };
        Ok(Some(Checkout {
            remote: remote(&local)?,
            branch: local.upstream_branch().or_else(|| local.branch()),
            head: local.head(),
            top,
        }))
    }

    /// The remote's URL, or an error that says how to do without one.
    pub(crate) fn remote_url(&self) -> Result<&str> {
        match &self.remote {
            Some((_, url)) => Ok(url),
            None => Err(anyhow::anyhow!("this checkout has no remote; pass --repo")),
        }
    }

    /// Whether HEAD is on a remote branch, as far as this clone knows: if
    /// not, the server can't fetch it.
    pub(crate) fn head_is_pushed(&self) -> bool {
        hod_git::Local::discover(&self.top).is_some_and(|l| l.head_is_pushed())
    }
}

/// `origin`, else the only remote; several and no `origin` is an error,
/// as gh makes it.
fn remote(local: &hod_git::Local) -> Result<Option<(String, String)>> {
    let names = local.remote_names();
    let name = if names.iter().any(|n| n == "origin") {
        "origin".to_string()
    } else {
        match names.as_slice() {
            [] => return Ok(None),
            [one] => one.clone(),
            _ => {
                return Err(anyhow::anyhow!(
                    "this checkout has remotes {} but no origin; pass --project, or --repo for run trigger",
                    names.join(", ")
                ));
            }
        }
    };
    Ok(local.remote_url(&name).map(|url| (name, url)))
}

/// Whether the CLI may ask: stdin and stdout are terminals and `CI` isn't
/// set (design/cli.md, section 3).
pub(crate) fn interactive() -> bool {
    std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::env::var_os("CI").is_none_or(|v| v.is_empty())
}

/// The project a command is about: `--project`, else the checkout's. `None`
/// outside a checkout.
pub(crate) fn project(api: &Api, org: &str, flag: Option<&str>) -> Result<Option<String>> {
    if let Some(p) = flag.filter(|p| !p.is_empty()) {
        return Ok(Some(p.to_string()));
    }
    let Some(checkout) = Checkout::here()? else {
        return Ok(None);
    };
    let Some((_, url)) = &checkout.remote else {
        return Ok(None);
    };
    project_of(api, org, url).map(Some)
}

/// The project for a repository URL, or an error with what to try.
pub(crate) fn project_of(api: &Api, org: &str, url: &str) -> Result<String> {
    let list: ProjectList = api.send(
        api.get(&format!("/orgs/{org}/projects"))
            .query(&[("repo", url)]),
    )?;
    match list.projects.into_iter().next() {
        Some(p) => Ok(p.name),
        None => Err(anyhow::anyhow!(
            "no project for {} in org {org}: the server hasn't run it yet\n  hod run list --all shows the org's runs; hod run trigger starts one",
            hod_api::repo_key(url).unwrap_or_else(|| url.to_string())
        )),
    }
}

/// Runs of `project` (or the org's) on `branch` at `sha`, newest first.
pub(crate) fn runs(
    api: &Api,
    org: &str,
    project: Option<&str>,
    branch: Option<&str>,
    sha: Option<&str>,
    limit: u32,
) -> Result<Vec<Run>> {
    let mut query = vec![("limit", limit.to_string())];
    if let Some(p) = project {
        query.push(("project", p.to_string()));
    }
    if let Some(b) = branch {
        query.push(("ref", b.to_string()));
    }
    if let Some(s) = sha {
        query.push(("sha", s.to_string()));
    }
    let page: RunPage = api.send(api.get(&format!("/orgs/{org}/runs")).query(&query))?;
    Ok(page.runs)
}

/// The run a command is about: the one given, else the newest run on this
/// branch, else (outside a checkout, on a terminal) one picked from the
/// newest runs.
pub(crate) fn run_or_newest(api: &Api, org: &str, given: Option<RunRef>) -> Result<RunRef> {
    if let Some(r) = given {
        return Ok(r);
    }
    if let Some(checkout) = Checkout::here()?
        && let Some((_, url)) = &checkout.remote
    {
        let project = project_of(api, org, url)?;
        let mut found = runs(
            api,
            org,
            Some(&project),
            checkout.branch.as_deref(),
            // On a detached HEAD, its commit's runs.
            match checkout.branch {
                Some(_) => None,
                None => checkout.head.as_deref(),
            },
            1,
        )?;
        // A branch built only by pull request runs (refs/pull/<n>/head):
        // HEAD's newest run.
        if found.is_empty()
            && checkout.branch.is_some()
            && let Some(head) = checkout.head.as_deref()
        {
            found = runs(api, org, Some(&project), None, Some(head), 1)?;
        }
        return match found.into_iter().next() {
            Some(r) => Ok((r.project, r.number)),
            None => Err(anyhow::Error::msg(match &checkout.branch {
                Some(b) => {
                    format!("{project} has no runs on {b}; pass a run, for example {project}#1")
                }
                None => {
                    format!("{project} has no runs of HEAD; pass a run, for example {project}#1")
                }
            })),
        };
    }
    pick(api, org)
}

/// The run of HEAD on this branch, waiting up to `wait` for the server to
/// create it: right after `git push`, its webhook may not have arrived yet.
pub(crate) fn run_of_head(api: &Api, org: &str, wait: Duration) -> Result<RunRef> {
    let Some(checkout) = Checkout::here()? else {
        return Err(anyhow::anyhow!(
            "not in a git checkout: pass a run, for example hod#12"
        ));
    };
    let url = checkout.remote_url()?;
    let project = project_of(api, org, url)?;
    let head = checkout
        .head
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("this checkout has no commits"))?;
    let short = short_sha(head);
    let deadline = Instant::now() + wait;
    let mut said = false;
    loop {
        // A push run is on refs/heads/<branch>; a pull request's run is on
        // refs/pull/<n>/head, so without one on the branch take any of HEAD.
        let mut found = runs(
            api,
            org,
            Some(&project),
            checkout.branch.as_deref(),
            Some(head),
            1,
        )?;
        if found.is_empty() && checkout.branch.is_some() {
            found = runs(api, org, Some(&project), None, Some(head), 1)?;
        }
        if let Some(r) = found.into_iter().next() {
            return Ok((r.project, r.number));
        }
        if Instant::now() >= deadline {
            let mut msg = format!("no run of {short} in {project} after {}s", wait.as_secs());
            if !checkout.head_is_pushed() {
                msg.push_str("\n  HEAD isn't pushed: git push, then hod watch");
            } else {
                msg.push_str("\n  does the pipeline's on: match this push? hod webhook deliveries shows what the server received");
            }
            return Err(anyhow::Error::msg(msg));
        }
        if !said {
            eprintln!(
                "waiting for a run of {short}{}…",
                checkout
                    .branch
                    .as_deref()
                    .map(|b| format!(" on {b}"))
                    .unwrap_or_default()
            );
            said = true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Asks which of the org's newest runs, on a terminal; otherwise says what
/// to pass.
fn pick(api: &Api, org: &str) -> Result<RunRef> {
    if !interactive() {
        return Err(anyhow::anyhow!(
            "which run? Pass one, for example hod#12 (or run this in a checkout of its repository)"
        ));
    }
    let recent = runs(api, org, None, None, None, 20)?;
    if recent.is_empty() {
        return Err(anyhow::anyhow!("org {org} has no runs yet"));
    }
    let now = OffsetDateTime::now_utc();
    let rows: Vec<[String; 4]> = recent
        .iter()
        .map(|r| {
            [
                format!("{}#{}", r.project, r.number),
                crate::output::run_state(r),
                short_ref(&r.git_ref).to_string(),
                format!("{} ago", crate::output::duration(now - r.created_at)),
            ]
        })
        .collect();
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    let items: Vec<String> = rows
        .iter()
        .map(|[run, state, git_ref, age]| format!("{run:w0$}  {state:w1$}  {git_ref:w2$}  {age}"))
        .collect();
    let i = dialoguer::FuzzySelect::new()
        .with_prompt("Run")
        .items(&items)
        .default(0)
        .interact()?;
    let r = &recent[i];
    Ok((r.project.clone(), r.number))
}

/// The first 12 characters of a commit SHA, as people read it. Server data
/// that isn't a SHA comes back whole rather than cut inside a character.
pub(crate) fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// A ref without `refs/heads/` or `refs/tags/`.
pub(crate) fn short_ref(r: &str) -> &str {
    r.strip_prefix("refs/heads/")
        .or_else(|| r.strip_prefix("refs/tags/"))
        .unwrap_or(r)
}

#[cfg(test)]
mod tests {
    use super::short_sha;

    #[test]
    fn short_sha_cuts_at_12_and_never_inside_a_character() {
        assert_eq!(short_sha("0123456789abcdef"), "0123456789ab");
        assert_eq!(short_sha("abc"), "abc");
        // The 12th byte is inside "é": the whole string, not a panic.
        assert_eq!(short_sha("0123456789aé"), "0123456789aé");
    }
}
