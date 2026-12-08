//! Starting runs (walking-skeleton.md, phases 3 and 5): by hand
//! (`hod trigger`) or from a forge webhook. Both fetch the pipeline at a
//! commit, compile it, check its `on:` triggers and plan the run.

use std::cell::RefCell;
use std::sync::Arc;

use buffa::{Message, MessageField};
use hod_forge::{DiffBase, Forge, ForgeRepo, RepoRef};
use hod_pipeline::ir;
use hod_store::{NewJob, NewRun, OrgId, RepoIdentity};
use uuid::Uuid;

use crate::git::{self, PIPELINE_FILE};
use crate::{App, advance};

/// Why a run couldn't start.
#[derive(Debug)]
pub enum Error {
    /// The request is wrong.
    Invalid(String),
    /// The repository or commit couldn't be fetched.
    Fetch(String),
    /// The forge has no such repository, or none Hod can see: on GitHub,
    /// one the App isn't installed on that isn't public.
    NotVisible(String),
    /// The commit has no pipeline file.
    NoPipeline(String),
    /// The pipeline doesn't compile, or its vars don't evaluate.
    Pipeline(String),
    /// The webhook delivery already started a run (another server got there
    /// first).
    AlreadyDone,
    /// [`Source::new_project_only`] was set, but the repository's project
    /// was there already (another trigger made it meanwhile).
    ProjectExists,
    /// Something on the server failed.
    Internal(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m)
            | Error::Fetch(m)
            | Error::NotVisible(m)
            | Error::NoPipeline(m)
            | Error::Pipeline(m)
            | Error::Internal(m) => f.write_str(m),
            Error::AlreadyDone => f.write_str("the delivery already started a run"),
            Error::ProjectExists => f.write_str("the repository's project exists already"),
        }
    }
}

impl std::error::Error for Error {}

impl From<git::Error> for Error {
    fn from(e: git::Error) -> Self {
        match e {
            git::Error::Invalid(m) => Error::Invalid(m),
            git::Error::Fetch(m) => Error::Fetch(m),
            git::Error::NoPipeline(m) => Error::NoPipeline(m),
            git::Error::Pipeline(m) => Error::Pipeline(m),
        }
    }
}

impl From<advance::Error> for Error {
    fn from(e: advance::Error) -> Self {
        Error::Internal(hod_api::Chain(&e).to_string())
    }
}

/// What names the repository a run would be of.
#[derive(Debug, Clone, Copy)]
pub enum Target<'a> {
    /// A URL from an API caller.
    Url(&'a str),
    /// A project, such as a schedule's.
    Project(&'a hod_store::Project),
}

/// The repository a run would be of, as its forge has it now (ADR-0023).
#[derive(Clone)]
pub struct Resolved {
    /// Where to fetch it from.
    pub repo_url: String,
    /// Its `owner/name`: the forge's name for it now, else the URL's path.
    pub name: String,
    /// Its forge, and the repository there, if it is on a configured one.
    pub forge: Option<(Arc<dyn Forge>, ForgeRepo)>,
    /// The project it was found through, which has no forge ID yet: it
    /// adopts this repository's, whatever the repository is called now.
    pub project: Option<uuid::Uuid>,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field("repo_url", &self.repo_url)
            .field("forge", &self.forge.as_ref().map(|(f, r)| (f.kind(), r)))
            .finish()
    }
}

impl Resolved {
    /// What its project is found by.
    pub fn identity(&self) -> RepoIdentity<'_> {
        match &self.forge {
            Some((f, r)) => RepoIdentity::Forge {
                forge: f.kind(),
                id: r.id,
                name: &self.name,
                clone_url: &r.clone_url,
                project: self.project,
            },
            None => RepoIdentity::Url(&self.repo_url),
        }
    }
}

/// The repository `target` names, as its forge has it now. A repository on
/// a configured forge is always looked up there, never taken by its URL
/// alone, so it can't start a second project: by its ID when Hod knows it
/// (which follows renames, and refuses a new repository under an old
/// name), else by name. A webhook's repository is the forge's own word,
/// taken as it is (forges.rs).
pub async fn resolve(app: &App, target: Target<'_>) -> Result<Resolved, Error> {
    let on_forge = |forge: &Arc<dyn Forge>, repo: ForgeRepo| Resolved {
        repo_url: repo.clone_url.clone(),
        name: repo.name.to_string(),
        forge: Some((forge.clone(), repo)),
        project: None,
    };
    let lookup = |forge: &Arc<dyn Forge>, name: &RepoRef, id: Option<i64>| {
        let (forge, name) = (forge.clone(), name.clone());
        async move {
            let found = forge
                .repository(&name, id)
                .await
                .map_err(|e| Error::Fetch(format!("looking up {name} on {}: {e}", forge.kind())))?;
            let repo = found.ok_or_else(|| {
                Error::NotVisible(match id {
                    Some(id) => format!(
                        "{name} (ID {id}) is no longer on {}, or Hod can't see it",
                        forge.kind()
                    ),
                    None => format!("{name} isn't on {}, or Hod can't see it", forge.kind()),
                })
            })?;
            Ok::<_, Error>(repo)
        }
    };
    let url = match target {
        Target::Project(p) => {
            if let (Some(kind), Some(id), Some(name)) = (&p.forge, p.forge_repo_id, &p.forge_repo) {
                let forge = app.forges.by_kind(kind).ok_or_else(|| {
                    Error::Fetch(format!(
                        "project {:?} is on {kind}, which isn't configured now",
                        p.name
                    ))
                })?;
                let name = RepoRef::parse_nested(name).ok_or_else(|| {
                    Error::Internal(format!("project {:?}: forge repository {name:?}", p.name))
                })?;
                return Ok(on_forge(forge, lookup(forge, &name, Some(id)).await?));
            }
            // From before its forge knew it: the repository its URL names
            // now, even renamed since, is this project's.
            if let Some((forge, name)) = app.forges.for_url(&p.repo_url) {
                let mut repo = on_forge(forge, lookup(forge, &name, None).await?);
                repo.project = Some(p.id);
                return Ok(repo);
            }
            p.repo_url.as_str()
        }
        Target::Url(url) => url,
    };
    match app.forges.for_url(url) {
        Some((forge, name)) => Ok(on_forge(forge, lookup(forge, &name, None).await?)),
        None => Ok(Resolved {
            repo_url: url.to_string(),
            name: full_name(url),
            forge: None,
            project: None,
        }),
    }
}

/// What a run would start from.
#[derive(Debug, Clone)]
pub struct Source {
    /// The repository.
    pub repo: Resolved,
    /// The event. Its `sha` is the commit (or an annotated tag when
    /// `peel_tag` is set). Its `ref` may be empty for a manual run: the
    /// default branch then. Its `changed_files` are filled in here.
    pub event: ir::Event,
    /// What `changed_files` compares the commit with.
    pub diff: DiffBase,
    /// `event.sha` may be a tag object.
    pub peel_tag: bool,
    /// What asked for the run: a webhook delivery or a schedule's fire is
    /// marked done with it.
    pub origin: Origin,
    /// Don't start a run if the commit is this one: the run's commit
    /// hasn't changed (a schedule's `only_if_changed`).
    pub unless_sha: Option<String>,
    /// The run's concurrency group and policy if the pipeline names none
    /// (a schedule's `overlap`).
    pub default_group: Option<(String, String)>,
    /// Start the run only if this creates the repository's project: the
    /// caller was checked only for creating one, before the pipeline was
    /// fetched. Fails with [`Error::ProjectExists`] otherwise, before
    /// anything is stored but the project's default branch.
    pub new_project_only: bool,
    /// The Hod user behind the run, if known: who triggered it by hand.
    /// Without one, the event's actor is looked up among the forge
    /// identities people signed in with (design/auth.md, section 5).
    pub actor_user: Option<hod_store::UserId>,
}

/// What asked for a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// An API call.
    Api,
    /// A webhook delivery.
    Delivery(Uuid),
    /// A schedule's fire.
    Fire(Uuid),
}

/// What [`start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// A run, with its ID.
    Run(Uuid),
    /// The pipeline's `on:` doesn't fire for the event, for this reason.
    NotTriggered(String),
    /// The commit is [`Source::unless_sha`]; the reason says so.
    Unchanged(String),
}

/// Who triggers a manual run.
#[derive(Debug, Clone, Copy)]
pub struct ManualActor<'a> {
    /// The user's name, or `admin` for the admin token.
    pub name: &'a str,
    /// The user, if not the admin token.
    pub user: Option<hod_store::UserId>,
}

/// Triggers a manual run of the head of `git_ref` (empty: the default
/// branch) of `repo` in `org`, by `actor`. A non-empty `sha` must be
/// that head, or the run is refused as [`Error::Invalid`].
/// Returns the run's ID.
/// With `new_project_only`, see [`Source::new_project_only`].
pub async fn trigger(
    app: &App,
    org: OrgId,
    repo: Resolved,
    sha: &str,
    git_ref: &str,
    actor: ManualActor<'_>,
    new_project_only: bool,
) -> Result<Uuid, Error> {
    let event = ir::Event {
        r#type: "manual".into(),
        sha: sha.to_string(),
        r#ref: git_ref.to_string(),
        actor: MessageField::some(ir::Actor {
            login: actor.name.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let source = Source {
        repo,
        event,
        diff: DiffBase::None,
        peel_tag: false,
        origin: Origin::Api,
        unless_sha: None,
        default_group: None,
        new_project_only,
        actor_user: actor.user,
    };
    match start(app, org, source).await? {
        Started::Run(id) => Ok(id),
        // Manual runs always fire, whatever the commit.
        Started::NotTriggered(why) | Started::Unchanged(why) => Err(Error::Internal(why)),
    }
}

/// The git client for a repository: with the forge's credential if it is
/// on one, else guarded. The error says why there is no credential.
/// Also whether it has the forge's credential.
async fn fetcher(
    app: &App,
    on_forge: Option<(&Arc<dyn Forge>, &RepoRef)>,
) -> Result<(git::Git, bool), String> {
    let auth = match on_forge {
        Some((f, repo)) => f
            .git_auth(repo)
            .await
            .map_err(|e| format!("getting a git credential for {repo}: {e}"))?,
        None => None,
    };
    // A URL not on a configured forge came from an org member: only public
    // addresses, unless the admin allows more.
    let egress = on_forge.is_none().then(|| app.egress.clone());
    let credentialed = auth.is_some();
    Ok((
        app.git.clone().with_auth(auth).guarded(egress),
        credentialed,
    ))
}

/// The default branch of `repo`, from its forge if the forge said, else
/// from the repository's `HEAD`, read as a run's fetch reads it: empty if
/// the repository has none.
pub async fn default_branch(app: &App, repo: &Resolved) -> Result<String, Error> {
    if let Some((_, r)) = &repo.forge
        && !r.default_branch.is_empty()
    {
        return Ok(r.default_branch.clone());
    }
    let on_forge = repo.forge.as_ref().map(|(f, r)| (f, &r.name));
    Ok(fetcher(app, on_forge)
        .await
        .map_err(Error::Fetch)?
        .0
        .default_branch(&repo.repo_url)
        .await?)
}

/// The project of `repo`, made before its first run if it has none: what
/// `POST /orgs/{org}/projects` and a GitHub App's installation events do
/// (design/connect-repository.md, sections 3 and 7). A new project is
/// `public` or not; an existing one keeps its setting. Returns whether this
/// made it.
pub async fn add_project(
    app: &App,
    org: OrgId,
    repo: &Resolved,
    public: bool,
) -> Result<(hod_store::Project, bool), Error> {
    let default_branch = default_branch(app, repo).await?;
    let name = project_name(&repo.name);
    app.store
        .ensure_project_as(org, repo.identity(), &name, &default_branch, public)
        .await
        .map_err(project_error)
}

/// Connects `project` again if it is Not connected and its forge's App
/// can see its repository now: a lookup through the App.
pub async fn reconnect_if_seen(
    app: &App,
    org: OrgId,
    project: &hod_store::Project,
    repo: &Resolved,
) -> Result<(), Error> {
    let (Some(_), Some((forge, r))) = (project.disconnected_at, &repo.forge) else {
        return Ok(());
    };
    let seen = forge
        .git_auth(&r.name)
        .await
        .map_err(|e| Error::Fetch(format!("checking the App's access to {}: {e}", r.name)))?
        .is_some();
    if seen {
        app.store
            .reconnect_projects(org, forge.kind(), &[r.id], None)
            .await
            .map_err(|e| Error::Internal(hod_api::Chain(&e).to_string()))?;
        tracing::info!(project = %project.name, "the forge's App sees the project's repository again");
    }
    Ok(())
}

/// Fetches, compiles and checks the pipeline for `src`, then plans the run.
pub async fn start(app: &App, org: OrgId, src: Source) -> Result<Started, Error> {
    // A schedule, or a manual run that names only a branch, runs whatever
    // the branch points to now; a webhook without a commit is wrong, not
    // "the head now".
    if src.event.sha.is_empty() && !matches!(src.event.r#type.as_str(), "schedule" | "manual") {
        return Err(Error::Invalid(
            "commit \"\": want a full SHA (40 lowercase hex characters)".into(),
        ));
    }
    let on_forge = src.repo.forge.as_ref().map(|(f, r)| (f, &r.name));
    let (git, credentialed) = fetcher(app, on_forge).await.map_err(Error::Fetch)?;
    let fetched = git
        .fetch(&git::Request {
            repo_url: &src.repo.repo_url,
            sha: &src.event.sha,
            git_ref: &src.event.r#ref,
            diff: &src.diff,
            peel_tag: src.peel_tag,
            default_branch: src
                .event
                .repository
                .as_option()
                .map_or("", |r| r.default_branch.as_str()),
            pull_request: src.event.r#type == "pull_request",
            // A forge's event says which ref the commit is on; a manual
            // caller only claims it.
            tip_only: src.event.r#type == "manual",
        })
        .await?;
    if src.unless_sha.as_deref() == Some(fetched.sha.as_str()) {
        let short: String = fetched.sha.chars().take(7).collect();
        return Ok(Started::Unchanged(format!(
            "{} is still at {short}, as for the last run",
            fetched.git_ref
        )));
    }
    if let Some(note) = &fetched.changed_note {
        tracing::info!(repo = %src.repo.repo_url, sha = %fetched.sha, "{note}");
    }
    let mut event = src.event;
    event.sha = fetched.sha.clone();
    event.r#ref = fetched.git_ref.clone();
    if matches!(event.r#type.as_str(), "manual" | "schedule") {
        event.branch = fetched
            .git_ref
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_string();
        event.tag = fetched
            .git_ref
            .strip_prefix("refs/tags/")
            .unwrap_or_default()
            .to_string();
    }
    event.changed_files = fetched.changed_files;
    let subject = fetched.subject;
    let repository = event.repository.get_or_insert_default();
    if repository.default_branch.is_empty() {
        repository.default_branch = fetched.default_branch.clone();
    }
    repository.full_name = src.repo.name.clone();
    if let Some((f, r)) = &src.repo.forge {
        repository.forge = f.kind().to_string();
        repository.id = r.id.to_string();
    }
    let full_name = repository.full_name.clone();
    hod_pipeline::event::derive(&mut event);
    let (published, _) =
        crate::components::prepare(app, org, &fetched.pipeline, &fetched.components)
            .await
            .map_err(|e| Error::Pipeline(e.0))?;
    let compiled = compile(fetched.pipeline, fetched.components, published, event).await?;
    let (pipeline_ir, event) = match compiled {
        Compiled::Ready(ready) => *ready,
        Compiled::NotTriggered(why) => return Ok(Started::NotTriggered(why)),
    };
    let policy = crate::components::policy(app, org)
        .await
        .map_err(|e| Error::Internal(e.0))?;
    crate::components::check_runs_job(&policy, &pipeline_ir).map_err(|e| Error::Pipeline(e.0))?;

    let name = project_name(&full_name);
    let (project, created) = app
        .store
        .ensure_project(org, src.repo.identity(), &name, &fetched.default_branch)
        .await
        .map_err(project_error)?;
    if src.new_project_only && !created {
        return Err(Error::ProjectExists);
    }
    // Fetched through the forge's App: it can see the repository again.
    if credentialed && let Some((f, r)) = &src.repo.forge {
        app.store
            .reconnect_projects(org, f.kind(), &[r.id], None)
            .await
            .map_err(|e| Error::Internal(hod_api::Chain(&e).to_string()))?;
    }
    // Who is behind the run: the caller of a manual run, else whoever
    // signed in to Hod with the forge account that sent the event.
    let actor_user = match (src.actor_user, &src.repo.forge) {
        (Some(u), _) => Some(u),
        (None, Some((f, _))) => {
            let id = event.actor.as_option().map_or("", |a| a.id.as_str());
            match f.identity_issuer() {
                Some(issuer) if !id.is_empty() => app
                    .store
                    .user_by_identity(issuer, id)
                    .await
                    .map_err(|e| Error::Internal(hod_api::Chain(&e).to_string()))?,
                _ => None,
            }
        }
        (None, None) => None,
    };
    let mut jobs = new_jobs(&pipeline_ir, &event);
    let group = with_groups(
        &pipeline_ir,
        &event,
        &project.name,
        src.default_group,
        &mut jobs,
    );
    let title = match event.pull_request.as_option() {
        Some(pr) if !pr.title.trim().is_empty() => pr.title.trim().to_string(),
        _ => subject,
    };
    let actor = event
        .actor
        .as_option()
        .map(|a| a.login.clone())
        .unwrap_or_default();
    let run = NewRun {
        project_id: project.id,
        title,
        actor,
        trigger: event.r#type.clone(),
        sha: event.sha.clone(),
        git_ref: event.r#ref.clone(),
        event: event.encode_to_vec(),
        pipeline_ir: pipeline_ir.encode_to_vec(),
        jobs,
        group,
        actor_user,
    };
    match advance::plan_run_for(&app.store, org, run, src.origin).await? {
        Some(id) => Ok(Started::Run(id)),
        None => Err(Error::AlreadyDone),
    }
}

/// Checks what a schedule of `repo` on `branch` (empty: the default
/// branch) would run, when it is saved: the branch must exist. What would
/// only stop its runs, such as a pipeline that doesn't compile now or a
/// repository that can't be read now, comes back as warnings.
pub async fn check_schedule(
    app: &App,
    repo: &Resolved,
    branch: &str,
    schedule: &str,
) -> Result<Vec<String>, Error> {
    let on_forge = repo.forge.as_ref().map(|(f, r)| (f, &r.name));
    let git = match fetcher(app, on_forge).await {
        Ok((git, _)) => git,
        Err(e) => return Ok(vec![e]),
    };
    let fetched = git
        .fetch(&git::Request {
            repo_url: &repo.repo_url,
            sha: "",
            git_ref: branch,
            diff: &DiffBase::None,
            peel_tag: false,
            default_branch: "",
            pull_request: false,
            tip_only: false,
        })
        .await;
    let fetched = match fetched.map_err(Error::from) {
        Ok(f) => f,
        Err(e @ Error::Invalid(_)) => return Err(e),
        Err(e) => return Ok(vec![e.to_string()]),
    };
    let mut event = ir::Event {
        r#type: "schedule".into(),
        name: schedule.to_string(),
        sha: fetched.sha.clone(),
        r#ref: fetched.git_ref.clone(),
        branch: fetched
            .git_ref
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_string(),
        repository: MessageField::some(ir::Repository {
            full_name: repo.name.clone(),
            default_branch: fetched.default_branch.clone(),
            ..Default::default()
        }),
        ..Default::default()
    };
    hod_pipeline::event::derive(&mut event);
    let published = match crate::components::prepare(
        app,
        app.org,
        &fetched.pipeline,
        &fetched.components,
    )
    .await
    {
        Ok((p, _)) => p,
        Err(e) => return Ok(vec![e.0]),
    };
    match compile(fetched.pipeline, fetched.components, published, event).await {
        // What `start` refuses a schedule's run for, the check reports.
        Ok(Compiled::Ready(ready)) => {
            let policy = crate::components::policy(app, app.org)
                .await
                .map_err(|e| Error::Internal(e.0))?;
            Ok(crate::components::check_runs_job(&policy, &ready.0)
                .err()
                .map(|e| e.0)
                .into_iter()
                .collect())
        }
        Ok(Compiled::NotTriggered(_)) => Ok(Vec::new()),
        Err(e @ Error::Pipeline(_)) => Ok(vec![e.to_string()]),
        Err(e) => Err(e),
    }
}

/// A compiled pipeline.
enum Compiled {
    /// Its IR and the event, ready to plan.
    Ready(Box<(ir::Pipeline, ir::Event)>),
    /// Its `on:` doesn't fire for the event, for this reason.
    NotTriggered(String),
}

/// Compiles the pipeline, checks its `on:` triggers, then checks that its
/// vars evaluate for the event, on a blocking thread: compiling is CPU work,
/// and the CEL checker runs wasm that can't run on a tokio thread at all
/// (ADR-0010). Triggers come before vars: vars may read fields the events
/// they don't fire for lack.
async fn compile(
    src: String,
    components: hod_pipeline::MapFiles,
    published: hod_pipeline::Published,
    event: ir::Event,
) -> Result<Compiled, Error> {
    with_checker(move |checker| {
        let pipeline = hod_pipeline::compile_with_published(
            PIPELINE_FILE,
            &src,
            &components,
            &published,
            checker,
        )
        .map_err(|d| Error::Pipeline(d.to_string()))?;
        let (fires, why) = hod_pipeline::plan::triggered(&pipeline.ir, &event);
        if !fires {
            return Ok(Compiled::NotTriggered(why));
        }
        pipeline
            .eval_vars(&event)
            .map_err(|e| Error::Pipeline(format!("{PIPELINE_FILE}: vars: {e}")))?;
        Ok(Compiled::Ready(Box::new((pipeline.ir, event))))
    })
    .await?
}

/// Runs `f` with a CEL checker on a blocking thread: the checker runs wasm
/// that can't run on a tokio thread at all (ADR-0010).
pub(crate) async fn with_checker<R: Send + 'static>(
    f: impl FnOnce(&mut hod_cel::Checker) -> R + Send + 'static,
) -> Result<R, Error> {
    thread_local! {
        // Loading the checker's wasm module is the slow part; keep one per
        // blocking thread (it isn't thread-safe).
        static CHECKER: RefCell<Option<hod_cel::Checker>> = const { RefCell::new(None) };
    }
    tokio::task::spawn_blocking(move || {
        CHECKER.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(
                    hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET)
                        .map_err(|e| Error::Internal(format!("CEL checker: {e}")))?,
                );
            }
            Ok(f(slot.as_mut().expect("just set")))
        })
    })
    .await
    .map_err(|e| Error::Internal(format!("CEL checker: {e}")))?
}

/// A store error from finding a run's project: the caller's when its URL
/// isn't one, or when the repository's name is held by another project.
pub(crate) fn project_error(e: hod_store::Error) -> Error {
    match e {
        hod_store::Error::NotRepoUrl(_) | hod_store::Error::RepoConflict(_) => {
            Error::Invalid(e.to_string())
        }
        e => Error::Internal(hod_api::Chain(&e).to_string()),
    }
}

/// "owner/name" from a repository URL's path, without `.git`.
pub(crate) fn full_name(repo_url: &str) -> String {
    let path = url::Url::parse(repo_url)
        .map(|u| u.path().to_string())
        .unwrap_or_default();
    let path = path.trim_matches('/');
    path.strip_suffix(".git").unwrap_or(path).to_string()
}

/// A project name from a repository's "owner/name": the last segment, with
/// characters that can't appear in API paths replaced by `-`.
pub(crate) fn project_name(full_name: &str) -> String {
    let last = full_name.rsplit('/').next().unwrap_or_default();
    let name: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(100)
        .collect();
    let name = name.trim_start_matches(['.', '-']).to_string();
    if hod_api::is_valid_name(&name) {
        name
    } else {
        "project".into()
    }
}

/// The jobs of a run of `ir` for `event`, to create `pending`. Their needs
/// name jobs, with each matrix expanded into its instances, so a job waits
/// for every instance of a matrix it needs.
pub fn new_jobs(ir: &ir::Pipeline, event: &ir::Event) -> Vec<NewJob> {
    let pull_request = event.pull_request.is_set();
    let protected = hod_pipeline::event::is_protected(event);
    let mut instances: std::collections::HashMap<&str, Vec<&str>> = Default::default();
    for j in &ir.jobs {
        instances
            .entry(hod_pipeline::job_key(j))
            .or_default()
            .push(&j.name);
    }
    ir.jobs
        .iter()
        .map(|j| {
            let m = j.matrix.as_option();
            NewJob {
                name: j.name.clone(),
                needs: j
                    .needs
                    .iter()
                    .flat_map(|n| instances.get(n.as_str()).into_iter().flatten())
                    .map(|n| n.to_string())
                    .collect(),
                runs_on: j.runs_on.clone(),
                capabilities: job_capabilities(j),
                // Only runners of its trust take it (KIL-198).
                protected,
                matrix_of: m.map_or_else(String::new, |m| m.job.clone()),
                matrix_index: m.map_or(0, |m| i32::try_from(m.index).unwrap_or(i32::MAX)),
                fail_fast: m.is_some_and(|m| m.fail_fast),
                // A limit past i32 is no limit, not a negative one.
                max_parallel: m.map_or(0, |m| i32::try_from(m.max_parallel).unwrap_or(i32::MAX)),
                group: None,
                error: None,
                // At most a century: the lease watcher's query turns it into
                // a Postgres interval, which a larger one overflows, failing
                // the sweep for every job.
                timeout_ms: i64::try_from(j.timeout_ms.min(MAX_TIMEOUT_MS)).unwrap_or(i64::MAX),
                // Posts run past the timeout, each within its own.
                post_ms: i64::try_from(hod_pipeline::post_ms(j).min(MAX_TIMEOUT_MS))
                    .unwrap_or(i64::MAX),
                // Host jobs share the runner's OS user: one with secrets
                // runs alone (secrets.md, phase S5).
                alone: hod_pipeline::has_secrets(j) && hod_pipeline::may_run_on_host(j),
                // It restores no cache another job could have written.
                credentialed: hod_pipeline::holds_credentials(j, pull_request),
                fresh: j.fresh,
            }
        })
        .collect()
}

/// The longest job `timeout:` the server stores: 100 years.
const MAX_TIMEOUT_MS: u64 = 100 * 365 * 86_400_000;

/// Evaluates a run's concurrency groups (pipeline-format.md, section 12):
/// sets each job's, and returns the run's: its pipeline's, the built-in
/// group of a pull request in `project`, or else `default`. A group that
/// doesn't evaluate fails its job, or every job for the run's group, with
/// `expression`.
pub fn with_groups(
    ir: &ir::Pipeline,
    event: &ir::Event,
    project: &str,
    default: Option<(String, String)>,
    jobs: &mut [NewJob],
) -> Option<(String, String)> {
    let pipeline = hod_pipeline::Pipeline::from_ir(ir.clone());
    let fail_all = |jobs: &mut [NewJob], why: String| {
        for j in jobs {
            j.error = Some(why.clone());
        }
    };
    let vars = match pipeline.eval_vars(event) {
        Ok(v) => v,
        Err(e) => {
            fail_all(jobs, format!("vars: {e}"));
            return None;
        }
    };
    for job in jobs.iter_mut() {
        let Some(def) = ir.jobs.iter().find(|d| d.name == job.name) else {
            continue;
        };
        match pipeline.job_group(def, event, &vars) {
            Ok(g) => job.group = g.map(|g| (g.name, g.policy.as_str().to_string())),
            Err(e) => job.error = Some(format!("concurrency: group: {e}")),
        }
    }
    match pipeline.run_group(event, &vars, project) {
        Ok(g) => g
            .map(|g| (g.name, g.policy.as_str().to_string()))
            .or(default),
        Err(e) => {
            fail_all(jobs, format!("concurrency: group: {e}"));
            None
        }
    }
}

/// The runner capabilities a job needs: `dind` for `docker: true`.
pub(crate) fn job_capabilities(job: &ir::Job) -> Vec<String> {
    let mut caps = Vec::new();
    if job.docker {
        caps.push(hod_api::CAPABILITY_DIND.to_string());
    }
    caps
}

#[cfg(test)]
mod tests {
    #[test]
    fn full_names() {
        assert_eq!(
            super::full_name("https://github.com/acme/app.git"),
            "acme/app"
        );
        assert_eq!(super::full_name("https://git.test/a/b/c/"), "a/b/c");
        assert_eq!(super::full_name("file:///tmp/x/repo"), "tmp/x/repo");
    }

    #[test]
    fn project_names_fit_in_paths() {
        assert_eq!(super::project_name("acme/app"), "app");
        assert_eq!(super::project_name("acme/my app+x"), "my-app-x");
        assert_eq!(super::project_name("acme/.hidden"), "hidden");
        assert_eq!(super::project_name(""), "project");
        assert_eq!(super::project_name("a/ü"), "project");
    }
}
