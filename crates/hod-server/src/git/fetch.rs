//! Fetches a pipeline file from a repository at a commit
//! (walking-skeleton.md, phase 3), through gitoxide (hod-git): the server
//! runs no git binary (KIL-89).
//!
//! Repository URLs come from API callers, so fetches are fenced in:
//! - only the configured URL schemes (never `ext::`, which gix doesn't
//!   implement anyway);
//! - no system or user config, no hooks or templates, no prompts;
//! - a fresh bare repository per fetch, deleted afterwards;
//! - a deadline, after which the fetch stops;
//! - URLs with credentials in them are refused, so none end up in the
//!   database;
//! - URLs not under a configured forge resolve only to public addresses
//!   and those `HOD_OUTBOUND_ALLOW` allows, never to cloud metadata, and
//!   follow no redirects (design/public-exposure.md, section 7).
//!
//! Only commits and trees are fetched (`filter blob:none`, where the remote
//! can filter), then the pipeline file's blob alone.
//!
//! For forge events it also lists the files the commit changes
//! (`event.changed_files`, design/forges.md): forges cap or omit file
//! lists in their payloads, so the server diffs trees itself.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hod_api::Chain;
use hod_forge::DiffBase;
use hod_git::gix::{self, ObjectId};
use hod_git::{Fetch, Http, Interrupt, RemoteRef, Session};
use uuid::Uuid;

/// The pipeline file, relative to the repository root.
pub const PIPELINE_FILE: &str = ".hod/pipeline.yaml";
/// The largest pipeline file accepted.
const MAX_PIPELINE_BYTES: u64 = 1 << 20;
/// The largest `component.yaml` accepted.
const MAX_MANIFEST_BYTES: u64 = 64 << 10;
/// Most local components one pipeline may use.
const MAX_COMPONENTS: usize = 64;
/// How long a whole fetch may take.
const DEADLINE: Duration = Duration::from_secs(60);

/// What went wrong fetching.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The request is wrong: a bad URL, SHA or ref.
    Invalid(String),
    /// The repository or commit couldn't be fetched.
    Fetch(String),
    /// The commit has no pipeline file.
    NoPipeline(String),
    /// The pipeline file can't be used: too large, or not UTF-8.
    Pipeline(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Fetch(m) | Error::NoPipeline(m) | Error::Pipeline(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for Error {}

/// A fetched pipeline file.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The file's contents.
    pub pipeline: String,
    /// The local components it uses: each one's `component.yaml`, and what
    /// every path under its directory is, for the compiler.
    pub components: hod_pipeline::MapFiles,
    /// The full ref the run is for: the requested one, or the default
    /// branch's.
    pub git_ref: String,
    /// The repository's default branch name, empty if the remote didn't say.
    pub default_branch: String,
    /// The commit: the requested SHA, or the commit an annotated tag points
    /// to.
    pub sha: String,
    /// Files the commit changes compared with the diff base, sorted.
    pub changed_files: Vec<String>,
    /// Why `changed_files` lists every file instead of a diff, if it does.
    pub changed_note: Option<String>,
    /// The commit message's first line, trimmed; empty if it has none.
    pub subject: String,
}

/// What to fetch.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// The repository.
    pub repo_url: &'a str,
    /// The commit, or an annotated tag object when `peel_tag` is set.
    /// Empty: the commit `git_ref` points to now (scheduled runs).
    pub sha: &'a str,
    /// A branch name, a full ref, or empty for the default branch.
    pub git_ref: &'a str,
    /// What `changed_files` compares the commit with.
    pub diff: &'a DiffBase,
    /// `sha` may be a tag object: use the commit it points to.
    pub peel_tag: bool,
    /// The default branch as the forge said it, if it did: new branches are
    /// compared with it. Otherwise the remote's `HEAD` says.
    pub default_branch: &'a str,
    /// `git_ref` may be a pull request's `refs/pull/<n>/head`.
    pub pull_request: bool,
    /// A given `sha` must be `git_ref`'s tip now (manual runs): otherwise
    /// any commit the forge serves could run as a ref it isn't on, with
    /// that ref's secrets, OIDC claims and cache scope (KIL-196).
    pub tip_only: bool,
}

/// Fetches repositories.
#[derive(Clone)]
pub struct Git {
    protocols: Vec<String>,
    auth: Option<hod_forge::GitAuth>,
    tls: Arc<rustls::ClientConfig>,
    /// The SSRF guard, for URLs org members supply.
    egress: Option<hod_egress::Policy>,
    /// This fetch's guard, made fresh per fetch so its refusal note is
    /// its own.
    guard: Option<hod_egress::Guard>,
}

impl std::fmt::Debug for Git {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git")
            .field("protocols", &self.protocols)
            .field("auth", &self.auth)
            .field("egress", &self.egress)
            .finish_non_exhaustive()
    }
}

/// [`Request`], owned, for the blocking fetch.
struct Owned {
    repo_url: String,
    sha: String,
    git_ref: String,
    diff: DiffBase,
    peel_tag: bool,
    default_branch: String,
    tip_only: bool,
}

/// One commit, with nothing before it.
const DEPTH_1: Option<NonZeroU32> = NonZeroU32::new(1);

impl Git {
    /// Fetches only over these URL schemes.
    pub fn new(protocols: &[String]) -> Git {
        Git {
            protocols: protocols.to_vec(),
            auth: None,
            egress: None,
            guard: None,
            tls: hod_git::tls_config(None)
                .expect("the system's roots and aws-lc-rs's default versions always make a config"),
        }
    }

    /// Authenticates to the forge with `auth`, so private repositories on it
    /// can be read. The header goes only to URLs under the forge's.
    pub fn with_auth(mut self, auth: Option<hod_forge::GitAuth>) -> Git {
        self.auth = auth;
        self
    }

    /// Guards the fetch with `policy`, if given: the URL must resolve to
    /// addresses it allows, and redirects aren't followed. For URLs not
    /// under a configured forge, which org members supply.
    pub fn guarded(mut self, policy: Option<hod_egress::Policy>) -> Git {
        self.egress = policy;
        self
    }

    /// Fetches [`PIPELINE_FILE`] at `sha` from `repo_url`. `git_ref` is a
    /// branch name or a full `refs/heads/` or `refs/tags/` ref; empty means
    /// the default branch. For tests: the server fetches with the whole
    /// request a trigger makes.
    pub async fn fetch_pipeline(
        &self,
        repo_url: &str,
        sha: &str,
        git_ref: &str,
    ) -> Result<Fetched, Error> {
        self.fetch(&Request {
            repo_url,
            sha,
            git_ref,
            diff: &DiffBase::None,
            peel_tag: false,
            default_branch: "",
            pull_request: false,
            tip_only: false,
        })
        .await
    }

    /// The default branch of `repo_url`, from its `HEAD`: empty if `HEAD`
    /// names no branch, as in an empty repository. Fails as a fetch would
    /// when the repository can't be read.
    pub async fn default_branch(&self, repo_url: &str) -> Result<String, Error> {
        let mut git = self.clone();
        git.guard = self.egress.as_ref().map(hod_egress::Policy::guard);
        git.check_url(repo_url)?;
        let url = repo_url.to_string();
        tokio::task::spawn_blocking(move || {
            let interrupt = Interrupt::at(Instant::now() + DEADLINE);
            let mut session = git.connect(&url, &interrupt)?;
            let refs = session
                .ls_refs(&["HEAD"])
                .map_err(|e| git.failed(&interrupt, e))?;
            Ok(refs
                .iter()
                .find(|r| r.name == "HEAD")
                .and_then(|h| h.target.as_deref()?.strip_prefix("refs/heads/"))
                .unwrap_or_default()
                .to_string())
        })
        .await
        .map_err(|e| Error::Fetch(format!("reading the default branch: {e}")))?
    }

    /// Fetches [`PIPELINE_FILE`] at a commit, and the files it changes.
    pub async fn fetch(&self, req: &Request<'_>) -> Result<Fetched, Error> {
        let mut git = self.clone();
        git.guard = self.egress.as_ref().map(hod_egress::Policy::guard);
        git.check_url(req.repo_url)?;
        if !req.sha.is_empty() {
            check_sha(req.sha)?;
        }
        let requested = if req.git_ref.is_empty() {
            String::new()
        } else if req.pull_request && is_pull_ref(req.git_ref) {
            req.git_ref.to_string()
        } else {
            full_ref(req.git_ref)?
        };
        if !requested.is_empty()
            && gix::validate::reference::name(requested.as_str().into()).is_err()
        {
            return Err(Error::Invalid(format!("invalid ref {:?}", req.git_ref)));
        }
        let owned = Owned {
            repo_url: req.repo_url.to_string(),
            sha: req.sha.to_string(),
            git_ref: requested,
            diff: req.diff.clone(),
            peel_tag: req.peel_tag,
            default_branch: req.default_branch.to_string(),
            tip_only: req.tip_only,
        };
        tokio::task::spawn_blocking(move || git.fetch_blocking(&owned))
            .await
            .map_err(|e| Error::Fetch(format!("fetching: {e}")))?
    }

    fn http(&self, url: &str) -> Http {
        Http {
            header: self.auth.as_ref().and_then(|a| a.header_for(url)),
            tls: self.tls.clone(),
            guard: self.guard.clone(),
        }
    }

    fn connect(&self, url: &str, interrupt: &Interrupt) -> Result<Session, Error> {
        Session::connect(url, &self.http(url), interrupt).map_err(|e| self.failed(interrupt, e))
    }

    /// The error for a failed remote operation: the guard's fixed text if
    /// it refused the host (gix flattens the resolver's error into its
    /// own), else what went wrong, or that it timed out.
    fn failed(&self, interrupt: &Interrupt, e: hod_git::Error) -> Error {
        Error::Fetch(self.plain(interrupt, e))
    }

    /// [`Git::failed`]'s text.
    fn plain(&self, interrupt: &Interrupt, e: hod_git::Error) -> String {
        match self.guard.as_ref().and_then(hod_egress::Guard::refused) {
            Some(r) => r.to_string(),
            None => plain(interrupt, e),
        }
    }

    fn fetch_blocking(&self, req: &Owned) -> Result<Fetched, Error> {
        let interrupt = Interrupt::at(Instant::now() + DEADLINE);
        let dir = TempRepo::new()?;
        let repo = hod_git::init_bare(&dir.0).map_err(|e| Error::Fetch(Chain(&e).to_string()))?;
        let url = req.repo_url.as_str();

        // One listing for every ref this fetch may need.
        let mut wanted = vec!["HEAD".to_string()];
        if !req.git_ref.is_empty() {
            wanted.push(req.git_ref.clone());
        }
        match &req.diff {
            DiffBase::Branch(b) => wanted.push(format!("refs/heads/{b}")),
            DiffBase::NewBranch if !req.default_branch.is_empty() => {
                wanted.push(format!("refs/heads/{}", req.default_branch));
            }
            _ => {}
        }
        let mut session = self.connect(url, &interrupt)?;
        let prefixes: Vec<&str> = wanted.iter().map(String::as_str).collect();
        let refs = session
            .ls_refs(&prefixes)
            .map_err(|e| self.failed(&interrupt, e))?;
        let find = |name: &str| refs.iter().find(|r| r.name == name);
        let default_branch = find("HEAD")
            .and_then(|h| h.target.as_deref()?.strip_prefix("refs/heads/"))
            .unwrap_or_default()
            .to_string();
        let git_ref = if !req.git_ref.is_empty() {
            req.git_ref.clone()
        } else if !default_branch.is_empty() {
            format!("refs/heads/{default_branch}")
        } else {
            return Err(Error::Invalid(
                "the repository has no default branch; pass a ref".into(),
            ));
        };
        // The default branch's tip is HEAD's, which the listing has. An
        // annotated tag's commit, not the tag: the run starts from a
        // commit, and the fetch below wants one.
        let tip = find(&git_ref)
            .or_else(|| find("HEAD").filter(|h| h.target.as_deref() == Some(git_ref.as_str())))
            .map(|r| r.peeled.unwrap_or(r.id).to_string());
        let sha = if req.sha.is_empty() || req.tip_only {
            let Some(tip) = tip else {
                return Err(Error::Invalid(format!("{git_ref} doesn't exist")));
            };
            check_sha(&tip)?;
            if !req.sha.is_empty() && req.sha != tip {
                return Err(Error::Invalid(format!(
                    "commit {} is not the tip of {git_ref} (at {}): a manual run runs a ref's current commit; pass only the ref, or push the commit to it",
                    short(&req.sha),
                    short(&tip)
                )));
            }
            tip
        } else {
            req.sha.clone()
        };
        let id = object_id(&sha)?;
        session
            .fetch(
                &repo,
                &[id],
                Fetch {
                    depth: DEPTH_1,
                    no_blobs: true,
                },
                &interrupt,
            )
            .map_err(|e| {
                Error::Fetch(format!(
                    "fetching commit {sha}: {}",
                    self.plain(&interrupt, e)
                ))
            })?;
        let commit = if req.peel_tag {
            repo.find_object(id)
                .ok()
                .and_then(|o| o.peel_to_commit().ok())
                .ok_or_else(|| Error::Invalid(format!("{sha} is not a commit or a tag of one")))?
        } else {
            repo.find_commit(id)
                .map_err(|e| Error::Fetch(format!("{sha}: {}", hod_git::describe(&e))))?
        };
        let sha = commit.id.to_string();
        let subject = subject(commit.message_raw_sloppy());
        let tree = commit
            .tree()
            .map_err(|e| Error::Fetch(format!("{sha}: {}", hod_git::describe(&e))))?;
        // Whether the file exists comes from the commit's tree, which the
        // fetch brought. Its blob is fetched next, so a failure there is a
        // fetch failure, retried, not a missing file.
        let entry = tree
            .lookup_entry_by_path(PIPELINE_FILE)
            .map_err(|e| Error::Fetch(format!("{sha}: {}", hod_git::describe(&e))))?
            .filter(|e| e.mode().is_blob_or_symlink())
            .ok_or_else(|| Error::NoPipeline(format!("no {PIPELINE_FILE} at commit {sha}")))?;
        let blob = entry.object_id();
        // Remotes that can't filter sent every blob already.
        self.fetch_blobs(&repo, url, &interrupt, std::iter::once(blob), PIPELINE_FILE)?;
        let data = read_blob(&repo, PIPELINE_FILE, blob, MAX_PIPELINE_BYTES)?;
        let pipeline = String::from_utf8(data)
            .map_err(|_| Error::Pipeline(format!("{PIPELINE_FILE} is not UTF-8")))?;
        let components = self.components(&repo, url, &interrupt, &tree, &pipeline)?;
        let base_branch = if req.default_branch.is_empty() {
            default_branch.as_str()
        } else {
            req.default_branch.as_str()
        };
        let changed = Changed {
            git: self,
            repo: &repo,
            url,
            interrupt: &interrupt,
            refs: &refs,
            tree: &tree,
        };
        let (changed_files, changed_note) = changed.files(&git_ref, base_branch, &req.diff);
        Ok(Fetched {
            pipeline,
            components,
            git_ref,
            default_branch,
            sha,
            changed_files,
            changed_note,
            subject,
        })
    }

    /// The files of the local components and group files `pipeline` uses,
    /// from the commit's tree: every path under each component's directory,
    /// with its kind, each `component.yaml`, each group file
    /// (`from: ./.hod/jobs/…`) and the components it uses, and the symlinks
    /// on the way with what they point to inside the repository, followed as
    /// `hod local run` follows them (`hod_pipeline::files::resolve`). A
    /// component or group file that isn't there is left to the compiler to
    /// report.
    fn components(
        &self,
        repo: &gix::Repository,
        url: &str,
        interrupt: &Interrupt,
        tree: &gix::Tree<'_>,
        pipeline: &str,
    ) -> Result<hod_pipeline::MapFiles, Error> {
        use hod_pipeline::{FileKind, Files as _};
        let mut files = hod_pipeline::MapFiles::default();
        let dirs = hod_pipeline::component_refs(pipeline);
        let groups = hod_pipeline::group_refs(pipeline);
        // A local template or a group file may use published components too.
        if !hod_pipeline::published_refs(pipeline).is_empty()
            || !dirs.is_empty()
            || !groups.is_empty()
        {
            self.lock_file(repo, url, interrupt, tree, &mut files)?;
        }
        if dirs.len() > MAX_COMPONENTS {
            return Err(Error::Pipeline(format!(
                "{PIPELINE_FILE} uses more than {MAX_COMPONENTS} local components"
            )));
        }
        if groups.len() > hod_pipeline::MAX_GROUP_FILES {
            return Err(Error::Pipeline(format!(
                "{PIPELINE_FILE} uses more than {} group files",
                hod_pipeline::MAX_GROUP_FILES
            )));
        }
        let mut found = Found::default();
        // Templates' and group files' own local components count towards
        // the limit too.
        let (dirs_len, mut nested) = (dirs.len(), 0usize);
        let mut todo = dirs;
        // Group files not read yet, as written in `from:`.
        let mut pending = groups;
        // Directories on the way to a group file, recorded without what
        // else is in them: a link to one, or a component in one, still
        // needs them recorded in full.
        let mut shallow: std::collections::HashSet<String> = std::collections::HashSet::new();
        // Each round records paths, then reads the links found, whose
        // targets are the next round's paths.
        for _ in 0..=MAX_LINKS {
            for path in std::mem::take(&mut todo) {
                record(tree, &path, &mut files, &mut found, true)?;
                shallow.remove(&path);
            }
            // A group file's path, one directory at a time up to a link,
            // without what else is in them.
            for g in &pending {
                for prefix in prefixes(g) {
                    if files.kind(prefix).is_none() {
                        record(tree, prefix, &mut files, &mut found, false)?;
                        if files.kind(prefix) == Some(FileKind::Dir) {
                            shallow.insert(prefix.to_string());
                        }
                    }
                    if files.kind(prefix) != Some(FileKind::Dir) {
                        break;
                    }
                }
            }
            let links = std::mem::take(&mut found.links);
            let blobs = links.iter().chain(&found.manifests).map(|(_, id)| *id);
            self.fetch_blobs(repo, url, interrupt, blobs, "components")?;
            for (path, id) in links {
                let target = String::from_utf8_lossy(&read_blob(repo, &path, id, MAX_LINK_BYTES)?)
                    .into_owned();
                if let Some(to) = hod_pipeline::files::link_target(&path, &target)
                    && (files.kind(&to).is_none() || shallow.contains(&to))
                {
                    // The target and the directories on the way, which
                    // may be links themselves.
                    for prefix in prefixes(&to) {
                        if files.kind(prefix).is_none()
                            || (prefix == to && shallow.contains(prefix))
                        {
                            todo.push(prefix.to_string());
                        }
                    }
                }
                files.insert_link(&path, &target);
            }
            for (path, id) in std::mem::take(&mut found.manifests) {
                let data = read_blob(repo, &path, id, MAX_MANIFEST_BYTES)?;
                // A template's component.yaml names the components its
                // steps use (templates don't nest, so one level).
                let from = "its templates";
                queue_refs(
                    &data,
                    &files,
                    &shallow,
                    &mut todo,
                    &mut nested,
                    dirs_len,
                    from,
                )?;
                files.files.insert(path, data);
            }
            // Group files whose path now leads to a file: read them, and
            // queue the components they use. One that doesn't lead
            // anywhere yet may once the links found are followed.
            let mut ready = Vec::new();
            pending.retain(|g| match hod_pipeline::files::resolve(&files, g) {
                Ok(None) => true,
                Ok(Some((real, kind @ (FileKind::File | FileKind::Executable)))) => {
                    ready.push((real, kind));
                    false
                }
                // A directory, or a link out of the repository: the
                // compiler reports it.
                _ => false,
            });
            let mut blobs = Vec::new();
            for (real, kind) in ready {
                if files.files.contains_key(&real) {
                    continue;
                }
                let entry = tree
                    .lookup_entry_by_path(&real)
                    .map_err(|e| Error::Fetch(format!("{real}: {}", hod_git::describe(&e))))?;
                if let Some(entry) = entry {
                    blobs.push((real, kind, entry.object_id()));
                }
            }
            let ids = blobs.iter().map(|(_, _, id)| *id);
            self.fetch_blobs(repo, url, interrupt, ids, "components")?;
            for (real, kind, id) in blobs {
                let max = hod_pipeline::MAX_GROUP_FILE_BYTES as u64;
                let data = read_blob(repo, &real, id, max)?;
                let from = "its templates and group files";
                queue_refs(
                    &data,
                    &files,
                    &shallow,
                    &mut todo,
                    &mut nested,
                    dirs_len,
                    from,
                )?;
                files.insert(&real, data, kind == FileKind::Executable);
            }
            if todo.is_empty() {
                break;
            }
        }
        Ok(files)
    }

    /// Adds `hod.lock` at the repository root, if the commit has one.
    fn lock_file(
        &self,
        repo: &gix::Repository,
        url: &str,
        interrupt: &Interrupt,
        tree: &gix::Tree<'_>,
        files: &mut hod_pipeline::MapFiles,
    ) -> Result<(), Error> {
        const MAX_LOCK_BYTES: u64 = 1 << 20;
        let path = hod_pipeline::lock::FILE;
        let Some(entry) = tree
            .lookup_entry_by_path(path)
            .map_err(|e| Error::Fetch(format!("{path}: {}", hod_git::describe(&e))))?
            .filter(|e| e.mode().is_blob())
        else {
            return Ok(());
        };
        let id = entry.object_id();
        self.fetch_blobs(repo, url, interrupt, std::iter::once(id), path)?;
        let data = read_blob(repo, path, id, MAX_LOCK_BYTES)?;
        files.insert(path, data, false);
        Ok(())
    }

    /// Fetches the blobs not here yet; `what` they are names them in a
    /// failure.
    fn fetch_blobs(
        &self,
        repo: &gix::Repository,
        url: &str,
        interrupt: &Interrupt,
        ids: impl Iterator<Item = ObjectId>,
        what: &str,
    ) -> Result<(), Error> {
        let missing: Vec<ObjectId> = ids.filter(|id| !repo.has_object(*id)).collect();
        if missing.is_empty() {
            return Ok(());
        }
        self.connect(url, interrupt)?
            .fetch(repo, &missing, Fetch::default(), interrupt)
            .map_err(|e| Error::Fetch(format!("fetching {what}: {}", self.plain(interrupt, e))))
    }

    fn check_url(&self, repo_url: &str) -> Result<(), Error> {
        let bad = |why: &str| {
            Err(Error::Invalid(format!(
                "repository URL {repo_url:?}: {why}"
            )))
        };
        let Ok(url) = url::Url::parse(repo_url) else {
            return bad("not a URL");
        };
        // The URL parser lowercases the scheme, gix doesn't: `HTTPS://`
        // would pass here and then fail to connect.
        if !repo_url.starts_with(&format!("{}:", url.scheme())) {
            return bad("write the scheme in lowercase");
        }
        if !self.protocols.iter().any(|p| p == url.scheme()) {
            return bad(&format!(
                "scheme {:?} is not allowed (allowed: {})",
                url.scheme(),
                self.protocols.join(", ")
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return bad("credentials in URLs are not accepted");
        }
        if url.scheme() != "file" && url.host_str().is_none_or(str::is_empty) {
            return bad("no host");
        }
        // An IP-literal host never reaches the guard's resolver.
        if let Some(guard) = &self.guard
            && matches!(url.scheme(), "http" | "https")
        {
            guard
                .check_url(&url)
                .map_err(|r| Error::Fetch(r.to_string()))?;
        }
        Ok(())
    }
}

/// Working out the files a commit changes.
struct Changed<'a> {
    git: &'a Git,
    repo: &'a gix::Repository,
    url: &'a str,
    interrupt: &'a Interrupt,
    refs: &'a [RemoteRef],
    tree: &'a gix::Tree<'a>,
}

impl Changed<'_> {
    /// The files the commit changes compared with `diff`'s base. Only trees
    /// are compared, so no file contents are fetched. When there is nothing
    /// to compare with (the base can't be fetched, as after a force push, or
    /// a new branch is the default branch), every file counts as changed:
    /// for "run if these files changed", running too much is the safe
    /// mistake.
    fn files(
        &self,
        git_ref: &str,
        default_branch: &str,
        diff: &DiffBase,
    ) -> (Vec<String>, Option<String>) {
        let branch_tip = |name: String| match self.refs.iter().find(|r| r.name == name) {
            Some(r) => Ok((name, r.id)),
            None => Err(format!("can't fetch {name}: it isn't on the remote")),
        };
        let base = match diff {
            DiffBase::None => return (Vec::new(), None),
            DiffBase::Before(b) | DiffBase::MergeBase(b) => match object_id(b) {
                Ok(id) => Ok((b.clone(), id)),
                Err(_) => Err(format!("{b:?} is not a commit SHA")),
            },
            DiffBase::Branch(branch) => branch_tip(format!("refs/heads/{branch}")),
            DiffBase::NewBranch => {
                let default = format!("refs/heads/{default_branch}");
                if default_branch.is_empty() || git_ref == default {
                    Err("a new default branch".into())
                } else {
                    // The default branch as HEAD names it, if the forge
                    // didn't say.
                    branch_tip(default.clone()).or_else(|e| {
                        self.refs
                            .iter()
                            .find(|r| r.name == "HEAD" && r.target.as_deref() == Some(&default))
                            .map(|r| (default.clone(), r.id))
                            .ok_or(e)
                    })
                }
            }
        };
        let (name, id) = match base {
            Ok(b) => b,
            Err(why) => return self.all_files(why),
        };
        let fetched = self.git.connect(self.url, self.interrupt).and_then(|s| {
            s.fetch(
                self.repo,
                &[id],
                Fetch {
                    depth: DEPTH_1,
                    no_blobs: true,
                },
                self.interrupt,
            )
            .map_err(|e| Error::Fetch(self.git.plain(self.interrupt, e)))
        });
        if let Err(e) = fetched {
            return self.all_files(format!("can't fetch {name}: {e}"));
        }
        match self.diff(id) {
            Ok(files) => (files, None),
            Err(e) => self.all_files(format!("can't diff with {name}: {e}")),
        }
    }

    fn diff(&self, base: ObjectId) -> Result<Vec<String>, String> {
        let d = hod_git::describe;
        let base = self
            .repo
            .find_object(base)
            .map_err(|e| d(&e))?
            .peel_to_commit()
            .map_err(|e| d(&e))?
            .tree()
            .map_err(|e| d(&e))?;
        hod_git::changed_files(self.repo, &base, self.tree).map_err(|e| e.to_string())
    }

    /// Every file at the commit, because of `why`.
    fn all_files(&self, why: String) -> (Vec<String>, Option<String>) {
        let mut rec = gix::traverse::tree::Recorder::default();
        match self.tree.traverse().breadthfirst(&mut rec) {
            Ok(()) => (
                sorted(
                    rec.records
                        .iter()
                        .filter(|e| !e.mode.is_tree())
                        .map(|e| e.filepath.to_string()),
                ),
                Some(format!("every file counts as changed: {why}")),
            ),
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "no changed files: {why}; listing files: {}",
                    hod_git::describe(&e)
                )),
            ),
        }
    }
}

/// The largest symlink target read for a component.
const MAX_LINK_BYTES: u64 = 4 << 10;
/// Most links followed for one path, as `hod_pipeline::files::resolve`.
const MAX_LINKS: usize = 40;
/// Most paths recorded for a pipeline's components.
const MAX_COMPONENT_PATHS: usize = 10_000;

/// What recording components' paths found that needs a blob.
#[derive(Default)]
struct Found {
    /// `component.yaml` files.
    manifests: Vec<(String, ObjectId)>,
    /// Symlinks, whose blobs hold their targets.
    links: Vec<(String, ObjectId)>,
}

/// Records what `path` is in `tree`, and with `descend` everything under
/// it for a directory; links and `component.yaml` files go to `found`.
fn record(
    tree: &gix::Tree<'_>,
    path: &str,
    files: &mut hod_pipeline::MapFiles,
    found: &mut Found,
    descend: bool,
) -> Result<(), Error> {
    use hod_pipeline::FileKind;
    let d = |e: &dyn std::fmt::Display| Error::Fetch(format!("components: {e}"));
    let Some(entry) = tree
        .lookup_entry_by_path(path)
        .map_err(|e| d(&hod_git::describe(&e)))?
    else {
        return Ok(());
    };
    let mode = entry.mode();
    let mut add = |files: &mut hod_pipeline::MapFiles,
                   path: String,
                   mode: gix::object::tree::EntryMode,
                   id: ObjectId| {
        let kind = if mode.is_tree() {
            FileKind::Dir
        } else if mode.is_link() {
            found.links.push((path.clone(), id));
            FileKind::Link
        } else if mode.is_executable() {
            FileKind::Executable
        } else {
            FileKind::File
        };
        if kind != FileKind::Link && kind != FileKind::Dir && path.ends_with("/component.yaml") {
            found.manifests.push((path.clone(), id));
        }
        files.add_kind(&path, kind);
    };
    add(files, path.to_string(), mode, entry.object_id());
    if !mode.is_tree() || !descend {
        return Ok(());
    }
    let sub = entry
        .object()
        .map_err(|e| d(&hod_git::describe(&e)))?
        .into_tree();
    let mut rec = gix::traverse::tree::Recorder::default();
    sub.traverse()
        .breadthfirst(&mut rec)
        .map_err(|e| d(&hod_git::describe(&e)))?;
    if files.kinds.len() + rec.records.len() > MAX_COMPONENT_PATHS {
        return Err(Error::Pipeline(format!(
            "the components {PIPELINE_FILE} uses reach more than {MAX_COMPONENT_PATHS} paths"
        )));
    }
    for r in rec.records {
        add(files, format!("{path}/{}", r.filepath), r.mode, r.oid);
    }
    Ok(())
}

/// The paths on the way to `path` (normalised, relative), ending with it:
/// `a`, `a/b`, `a/b/c` for `a/b/c`.
fn prefixes(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .map(move |(i, _)| &path[..i])
        .chain(std::iter::once(path))
}

/// Queues the local components `data` (a template's component.yaml or a
/// group file) uses that aren't recorded in full (`shallow` ones aren't)
/// nor queued yet, counting them in `nested`. More than [`MAX_COMPONENTS`]
/// with the pipeline's own `dirs_len` are refused, naming `from`.
fn queue_refs(
    data: &[u8],
    files: &hod_pipeline::MapFiles,
    shallow: &std::collections::HashSet<String>,
    todo: &mut Vec<String>,
    nested: &mut usize,
    dirs_len: usize,
    from: &str,
) -> Result<(), Error> {
    use hod_pipeline::Files as _;
    for dir in hod_pipeline::component_refs(&String::from_utf8_lossy(data)) {
        if (files.kind(&dir).is_none() || shallow.contains(&dir)) && !todo.contains(&dir) {
            todo.push(dir);
            *nested += 1;
        }
    }
    if dirs_len + *nested > MAX_COMPONENTS {
        return Err(Error::Pipeline(format!(
            "{PIPELINE_FILE} and {from} use more than {MAX_COMPONENTS} local components"
        )));
    }
    Ok(())
}

/// A blob's contents, refused when over `max` bytes.
fn read_blob(repo: &gix::Repository, path: &str, id: ObjectId, max: u64) -> Result<Vec<u8>, Error> {
    let size = repo
        .find_header(id)
        .map_err(|e| Error::Fetch(format!("{path}: {}", hod_git::describe(&e))))?
        .size();
    if size > max {
        return Err(Error::Pipeline(format!(
            "{path} is larger than {max} bytes"
        )));
    }
    Ok(repo
        .find_blob(id)
        .map_err(|e| Error::Fetch(format!("{path}: {}", hod_git::describe(&e))))?
        .take_data())
}

fn plain(interrupt: &Interrupt, e: hod_git::Error) -> String {
    if interrupt.timed_out() {
        format!("timed out after {}s", DEADLINE.as_secs())
    } else {
        Chain(&e).to_string()
    }
}

/// Paths, sorted, without duplicates.
fn sorted(paths: impl Iterator<Item = String>) -> Vec<String> {
    let mut files: Vec<String> = paths.collect();
    files.sort();
    files.dedup();
    files
}

/// A checked SHA as an object id.
fn object_id(sha: &str) -> Result<ObjectId, Error> {
    check_sha(sha)?;
    ObjectId::from_hex(sha.as_bytes()).map_err(|e| Error::Invalid(format!("commit {sha:?}: {e}")))
}

/// A pull request's head ref: `refs/pull/<number>/head` (Forgejo, GitHub)
/// or `refs/merge-requests/<iid>/head` (GitLab).
fn is_pull_ref(r: &str) -> bool {
    r.strip_prefix("refs/pull/")
        .or_else(|| r.strip_prefix("refs/merge-requests/"))
        .and_then(|r| r.strip_suffix("/head"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A branch name or a full ref, as a full ref.
fn full_ref(r: &str) -> Result<String, Error> {
    if r.starts_with("refs/heads/") || r.starts_with("refs/tags/") {
        Ok(r.to_string())
    } else if r.starts_with("refs/") || r.starts_with('-') {
        Err(Error::Invalid(format!(
            "ref {r:?}: use a branch name, refs/heads/<branch> or refs/tags/<tag>"
        )))
    } else {
        Ok(format!("refs/heads/{r}"))
    }
}

/// A commit's first 7 characters, for messages.
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// A full SHA-1 commit SHA. Runners check out SHA-1 repositories only, so
/// SHA-256 ones (64 characters) are refused here rather than at checkout.
fn check_sha(sha: &str) -> Result<(), Error> {
    let hex = sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if hex && sha.len() == 40 {
        Ok(())
    } else if hex && sha.len() == 64 {
        Err(Error::Invalid(format!(
            "commit {sha:?}: SHA-256 repositories aren't supported yet"
        )))
    } else {
        Err(Error::Invalid(format!(
            "commit {sha:?}: want a full SHA (40 lowercase hex characters)"
        )))
    }
}

/// A temporary directory, deleted on drop.
struct TempRepo(PathBuf);

impl TempRepo {
    fn new() -> Result<TempRepo, Error> {
        let dir = std::env::temp_dir().join(format!("hod-git-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::Fetch(format!("{}: {e}", dir.display())))?;
        Ok(TempRepo(dir))
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A commit message's first line, trimmed and at most 300 characters: what a
/// run is called when no pull request names it.
fn subject(message: &[u8]) -> String {
    let first = message.split(|b| *b == b'\n').next().unwrap_or_default();
    String::from_utf8_lossy(first)
        .trim()
        .chars()
        .take(300)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects() {
        assert_eq!(subject(b"  Fix it  \n\nBody"), "Fix it");
        assert_eq!(subject(b""), "");
        assert_eq!(subject(&[b'x'; 400]).len(), 300);
        assert_eq!(subject(b"caf\xc3\xa9\r\n"), "caf\u{e9}");
    }

    #[test]
    fn refs_and_shas() {
        assert_eq!(full_ref("main").unwrap(), "refs/heads/main");
        assert_eq!(full_ref("refs/tags/v1").unwrap(), "refs/tags/v1");
        assert!(full_ref("refs/pull/1/head").is_err());
        assert!(is_pull_ref("refs/pull/12/head"));
        assert!(!is_pull_ref("refs/pull/x/head"));
        assert!(!is_pull_ref("refs/pull/1/merge"));
        assert!(is_pull_ref("refs/merge-requests/3/head"));
        assert!(!is_pull_ref("refs/merge-requests/3/merge"));
        assert!(full_ref("--upload-pack=x").is_err());
        assert!(check_sha(&"a".repeat(40)).is_ok());
        assert!(check_sha(&"0".repeat(64)).is_err());
        assert!(check_sha("abc123").is_err());
        assert!(check_sha(&"A".repeat(40)).is_err());
        assert!(check_sha(&format!("-{}", "a".repeat(39))).is_err());
    }

    #[test]
    fn urls() {
        let git = Git::new(&["https".into()]);
        assert!(git.check_url("https://github.com/acme/app").is_ok());
        for bad in [
            "ext::sh -c touch% /tmp/pwned",
            "file:///etc",
            "http://github.com/acme/app",
            "https://user:pw@github.com/acme/app",
            "git@github.com:acme/app.git",
            "-oProxyCommand=x",
        ] {
            assert!(
                matches!(git.check_url(bad), Err(Error::Invalid(_))),
                "{bad}"
            );
        }
        assert!(
            Git::new(&["file".into()])
                .check_url("file:///tmp/repo")
                .is_ok()
        );
    }

    /// A guarded fetch of a private address gets the fixed text, whether
    /// the address is in the URL or a name resolves to it, and connects to
    /// nothing.
    #[tokio::test]
    async fn guarded_fetches_refuse_private_addresses() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let git =
            Git::new(&["https".into(), "http".into()]).guarded(Some(hod_egress::Policy::default()));
        for (url, host) in [
            (format!("https://127.0.0.1:{port}/x"), "127.0.0.1"),
            (format!("https://2130706433:{port}/x"), "127.0.0.1"),
            (
                format!("http://[::ffff:7f00:1]:{port}/x"),
                "[::ffff:7f00:1]",
            ),
            (format!("http://localhost:{port}/x"), "localhost"),
        ] {
            let e = git.fetch_pipeline(&url, "", "main").await.unwrap_err();
            assert_eq!(
                e,
                Error::Fetch(format!(
                    "{host} resolves to an address Hod doesn't fetch from (private, loopback or link-local); see HOD_OUTBOUND_ALLOW"
                )),
                "{url}"
            );
        }
        assert_eq!(
            listener.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "nothing connected"
        );

        // Unguarded, or allowed, it connects (and fails: nothing answers).
        for git in [
            Git::new(&["http".into()]),
            Git::new(&["http".into()]).guarded(Some(
                hod_egress::Policy::parse(&["127.0.0.0/8", "::1"]).unwrap(),
            )),
        ] {
            let url = format!("http://localhost:{port}/x");
            let fetch = tokio::spawn(async move { git.fetch_pipeline(&url, "", "main").await });
            let l = listener.try_clone().unwrap();
            let conn = tokio::task::spawn_blocking(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    match l.accept() {
                        Ok((conn, _)) => return Some(conn),
                        Err(_) if Instant::now() > deadline => return None,
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            })
            .await
            .unwrap();
            assert!(conn.is_some(), "connected");
            drop(conn);
            let e = fetch.await.unwrap().unwrap_err();
            assert!(!e.to_string().contains("HOD_OUTBOUND_ALLOW"), "{e}");
        }
    }

    /// gix follows a redirect unguarded, and not guarded, even to an
    /// allowed address.
    #[tokio::test]
    async fn guarded_fetches_follow_no_redirects() {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for conn in target.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(conn);
            }
        });
        let redirect = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = redirect.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in redirect.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut buf = [0u8; 4096];
                let _ = conn.read(&mut buf);
                let _ = write!(
                    conn,
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/y/info/refs?service=git-upload-pack\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        let url = format!("http://127.0.0.1:{port}/x");
        let allowed = hod_egress::Policy::parse(&["127.0.0.0/8"]).unwrap();
        let guarded = Git::new(&["http".into()]).guarded(Some(allowed));
        assert!(guarded.fetch_pipeline(&url, "", "main").await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 0, "guarded: not followed");
        let unguarded = Git::new(&["http".into()]);
        assert!(unguarded.fetch_pipeline(&url, "", "main").await.is_err());
        assert!(hits.load(Ordering::SeqCst) > 0, "unguarded: followed");
    }
}
