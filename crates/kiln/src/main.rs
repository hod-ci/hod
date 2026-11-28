//! The kiln binary: the Kiln CLI. `kiln runner start` finds or installs the
//! `kiln-runner` binary and hands over to it (ADR-0007).

use anyhow::Context as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use buffa::MessageField;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use kiln_pipeline::{Pipeline, ir};

mod api;
mod complete;
mod component;
mod components;
mod config;
mod console;
mod context;
mod deliveries;
mod github;
mod help;
mod login;
mod logs;
mod output;
mod publish;
mod run;
mod runner;
mod runner_tokens;
mod runs;
mod schedules;
mod secrets;
mod view;

/// Version, from KILN_VERSION at build time (set by Kiln's own pipeline).
const VERSION: &str = match option_env!("KILN_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Examples for `kiln logs` and `kiln runs logs`.
pub(crate) const LOGS_EXAMPLES: &str = "Examples:
  kiln logs --job test      the newest run on this branch, one job
  kiln logs kiln#12 -f      follow a run until it ends";

/// Examples for `kiln watch` and `kiln runs watch`.
pub(crate) const WATCH_EXAMPLES: &str = "Examples:
  git push && kiln watch && ./deploy   follow the push's run; deploy if it passed
  kiln watch kiln#12 --interval 10";

/// Examples for `kiln view` and `kiln runs view`.
pub(crate) const VIEW_EXAMPLES: &str = "Examples:
  kiln view                 the newest run on this branch
  kiln view kiln#12 -o json";

/// Default pipeline file, relative to the repository root.
const DEFAULT_FILE: &str = ".kiln/pipeline.yaml";

#[derive(Parser)]
#[command(name = "kiln", version = VERSION, about = "Kiln CI: validate, plan and run pipelines")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
    #[command(flatten)]
    server: api::ServerArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compile a pipeline and report problems
    Validate(FileArg),
    /// Show what a pipeline would do for an event, without running it
    #[command(after_help = "Examples:
  kiln plan                                     a push of this branch
  kiln plan --event pull_request --base main    a pull request into main
  kiln plan --event tag --ref v1.2.0 --expand   a tag, with cache presets and templates expanded")]
    Plan(PlanArgs),
    /// Run a pipeline on this machine, in Docker containers
    #[command(after_help = "Examples:
  kiln run                       every job a push of this branch would run
  kiln run --job test            test and the jobs it needs
  kiln run --network host        when containers can't reach the internet")]
    Run(run::RunArgs),
    /// Print the compiled pipeline IR (kiln.v1.Pipeline) as JSON
    Compile(FileArg),
    /// Save a server and its admin token, so other commands need neither
    #[command(after_help = "Examples:
  kiln login https://ci.example.com                            asks for the token
  echo \"$TOKEN\" | kiln login https://ci.example.com --with-token")]
    Login(login::LoginArgs),
    /// Forget a saved server and its token
    Logout(login::LogoutArgs),
    /// List, follow, trigger, rerun and cancel a server's runs
    Runs(runs::RunsCmd),
    /// Print a run's job logs; -f follows them (kiln runs logs)
    #[command(after_help = LOGS_EXAMPLES)]
    Logs(logs::LogsArgs),
    /// Follow a run until it ends, then exit with its result (kiln runs watch)
    #[command(after_help = WATCH_EXAMPLES)]
    Watch(view::WatchArgs),
    /// Show a run's jobs and why the failed ones failed (kiln runs view)
    #[command(after_help = VIEW_EXAMPLES)]
    View(view::ViewArgs),
    /// Run jobs for a server, and manage runner registration tokens
    #[command(subcommand)]
    Runner(runner::RunnerCmd),
    /// Connect a Kiln server to GitHub: `kiln github setup` registers its
    /// GitHub App
    #[command(subcommand)]
    Github(github::GithubCmd),
    /// See the webhook deliveries a server received
    #[command(subcommand)]
    Webhooks(deliveries::WebhooksCmd),
    /// Run a project's pipeline on a cron: create, list, pause and run
    /// schedules
    #[command(subcommand)]
    Schedules(schedules::SchedulesCmd),
    /// Store secrets on a server for pipelines to use: set, list and
    /// delete them; values are never shown
    #[command(subcommand)]
    Secrets(secrets::SecretsCmd),
    /// Write and test step components: `kiln component init`, `kiln
    /// component test`
    #[command(subcommand)]
    Component(component::ComponentCmd),
    /// Lock the published components a pipeline uses: `kiln components
    /// update` writes kiln.lock
    #[command(subcommand)]
    Components(components::ComponentsCmd),
    /// Print the line that turns on shell completion, with run numbers and
    /// job names from the server
    #[command(after_help = "Examples:
  source <(kiln completion bash)    try it in this shell
  kiln completion zsh >> ~/.zshrc   for every new shell")]
    Completion(complete::CompletionArgs),
    /// Print the version
    Version,
    /// Write the man pages and the Markdown command reference (just
    /// cli-docs)
    #[command(name = "__docs", hide = true)]
    Docs(help::DocsArgs),
}

#[derive(Args)]
pub(crate) struct FileArg {
    /// Pipeline file [default: .kiln/pipeline.yaml in the current directory or the repository root]
    #[arg(short, long, value_name = "FILE")]
    file: Option<PathBuf>,
}

#[derive(Args)]
struct PlanArgs {
    #[command(flatten)]
    file: FileArg,
    /// Also show what cache presets and templates expand to: a template's
    /// inputs, and which of its steps came from the pipeline
    #[arg(long)]
    expand: bool,
    #[command(flatten)]
    event: EventArgs,
}

/// The event to plan or run for.
#[derive(Args)]
pub(crate) struct EventArgs {
    /// JSON file with a kiln.v1.Event; overrides the event flags below
    #[arg(long, value_name = "FILE")]
    event_file: Option<PathBuf>,
    /// Event type
    #[arg(long, value_enum, default_value_t = EventType::Push)]
    event: EventType,
    /// Branch or tag name, or a full ref (manual: a tag needs refs/tags/)
    /// [default: the current git branch]
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
    /// pull_request: the base branch
    #[arg(long, default_value = "main")]
    base: String,
    /// Comma-separated changed files [default: none for push and tag; for
    /// pull_request, `git diff --name-only BASE...HEAD`]
    #[arg(long, value_name = "FILES")]
    changed: Option<String>,
    /// pull_request: the head branch is in a fork
    #[arg(long)]
    from_fork: bool,
    /// schedule: the schedule's name (event.name)
    #[arg(long, value_name = "NAME")]
    schedule: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum EventType {
    Push,
    PullRequest,
    Tag,
    Manual,
    Schedule,
}

/// The command tree, as `kiln` parses it and documents it.
fn cli_command() -> clap::Command {
    help::command(Cli::command())
}

fn main() -> ExitCode {
    // Before anything else: with COMPLETE set, the shell is asking for
    // completions (complete.rs).
    clap_complete::CompleteEnv::with_factory(cli_command).complete();
    let cli = match Cli::from_arg_matches(&cli_command().get_matches()) {
        Ok(cli) => cli,
        Err(e) => e.format(&mut cli_command()).exit(),
    };
    match run(cli.command, &cli.server) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("kiln: {e:#}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = anyhow::Result<T>;

fn run(cmd: Cmd, server: &api::ServerArgs) -> Result<ExitCode> {
    match cmd {
        Cmd::Completion(args) => complete::completion(args),
        Cmd::Docs(args) => help::docs(args, cli_command()),
        Cmd::Version => {
            println!("kiln {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Validate(f) => {
            let (path, compiled) = load(&f)?;
            let Some(p) = compiled else {
                return Ok(ExitCode::FAILURE);
            };
            let exprs = count_exprs(&p.ir);
            println!(
                "{}: ok ({} jobs, {exprs} expressions type-checked)",
                path.display(),
                p.ir.jobs.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Compile(f) => {
            let (_, compiled) = load(&f)?;
            let Some(p) = compiled else {
                return Ok(ExitCode::FAILURE);
            };
            println!("{}", serde_json::to_string_pretty(&p.ir)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Plan(args) => {
            let (_, compiled) = load(&args.file)?;
            let Some(p) = compiled else {
                return Ok(ExitCode::FAILURE);
            };
            let mut plan = kiln_pipeline::plan::plan(&p, &event(&args.event)?)?;
            plan.expand = args.expand;
            print!("{plan}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Run(args) => run::run(args),
        Cmd::Component(cmd) => component::run(cmd),
        Cmd::Components(cmd) => components::run(cmd, server),
        Cmd::Login(args) => login::login(args, server),
        Cmd::Logout(args) => login::logout(args),
        Cmd::Runs(cmd) => runs::runs_cmd(cmd, server),
        Cmd::Logs(args) => logs::logs(args, server),
        Cmd::Watch(args) => view::watch(args, server),
        Cmd::View(args) => view::view(args, server),
        Cmd::Runner(cmd) => runner::run(cmd, server),
        Cmd::Github(cmd) => github::run(cmd, server),
        Cmd::Webhooks(cmd) => deliveries::webhooks(cmd, server),
        Cmd::Schedules(cmd) => schedules::run(cmd, server),
        Cmd::Secrets(cmd) => secrets::run(cmd, server),
    }
}

/// The event from `--event-file`, or from the flags and local git state.
pub(crate) fn event(args: &EventArgs) -> Result<ir::Event> {
    let mut ev = match &args.event_file {
        Some(path) => {
            let data = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
            serde_json::from_str::<ir::Event>(&data).with_context(|| path.display().to_string())?
        }
        None => event_from_flags(args)?,
    };
    kiln_pipeline::event::derive(&mut ev);
    Ok(ev)
}

/// Compiles the pipeline file. Prints diagnostics and returns `None` if it
/// has problems.
pub(crate) fn load(f: &FileArg) -> Result<(PathBuf, Option<Pipeline>)> {
    let path = match &f.file {
        Some(p) => p.clone(),
        None => find_default()
            .ok_or_else(|| {
                format!(
                    "no {DEFAULT_FILE} in the current directory or the repository root; pass --file"
                )
            })
            .map_err(anyhow::Error::msg)?,
    };
    let src = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)?;
    let shown = path.to_string_lossy().into_owned();
    // Components (`uses: ./...`) are read from the same working tree;
    // published ones from the cache, fetched by the digests kiln.lock pins.
    let root = run::project_root(&path);
    let files = kiln_pipeline::FsFiles::new(&root);
    let (published, _) = components::published(&root, &src)?;
    match kiln_pipeline::compile_with_published(&shown, &src, &files, &published, &mut checker) {
        Ok(p) => Ok((path, Some(p))),
        Err(diags) => {
            eprintln!("{diags}");
            let n = diags.items.len();
            eprintln!("{shown}: {n} problem{}", if n == 1 { "" } else { "s" });
            Ok((path, None))
        }
    }
}

/// The pipeline file here, or at the repository root.
pub(crate) fn find_pipeline() -> Option<PathBuf> {
    find_default()
}

fn find_default() -> Option<PathBuf> {
    let here = Path::new(DEFAULT_FILE);
    if here.is_file() {
        return Some(here.to_path_buf());
    }
    let root = git(&["rev-parse", "--show-toplevel"])?;
    let p = Path::new(&root).join(DEFAULT_FILE);
    p.is_file().then_some(p)
}

fn count_exprs(p: &ir::Pipeline) -> usize {
    fn template(t: &ir::Template) -> usize {
        t.parts
            .iter()
            .filter(|p| {
                matches!(
                    p.part,
                    Some(ir::__buffa::oneof::template_part::Part::Expr(_))
                )
            })
            .count()
    }
    let mut n = p.vars.len();
    for j in &p.jobs {
        n += usize::from(j.condition.is_set()) + j.image.as_option().map_or(0, template);
        n += j.env.values().map(template).sum::<usize>();
        for s in &j.steps {
            n += usize::from(s.condition.is_set()) + s.env.values().map(template).sum::<usize>();
        }
    }
    n
}

/// Builds an event from flags and the local git state.
fn event_from_flags(a: &EventArgs) -> Result<ir::Event> {
    let mut ev = ir::Event {
        sha: git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "0".repeat(40)),
        actor: MessageField::some(ir::Actor {
            login: git(&["config", "user.name"]).unwrap_or_default(),
            ..Default::default()
        }),
        repository: MessageField::some(ir::Repository {
            default_branch: default_branch(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let name = match (&a.git_ref, a.event) {
        (Some(r), _) => r.clone(),
        (None, EventType::Tag) => {
            return Err(anyhow::anyhow!("plan: --event tag needs --ref <tag>"));
        }
        (None, _) => git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default(),
    };
    let name = name
        .strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(&name)
        .to_string();
    match a.event {
        EventType::Push => {
            ev.r#type = "push".into();
            ev.r#ref = format!("refs/heads/{name}");
            ev.branch = name;
        }
        EventType::Tag => {
            ev.r#type = "tag".into();
            ev.r#ref = format!("refs/tags/{name}");
            ev.tag = name;
        }
        EventType::Schedule => {
            ev.r#type = "schedule".into();
            ev.r#ref = format!("refs/heads/{name}");
            ev.branch = name;
        }
        EventType::Manual => {
            ev.r#type = "manual".into();
            match a
                .git_ref
                .as_deref()
                .and_then(|r| r.strip_prefix("refs/tags/"))
            {
                Some(tag) => {
                    ev.r#ref = format!("refs/tags/{tag}");
                    ev.tag = tag.to_string();
                }
                None => {
                    ev.r#ref = format!("refs/heads/{name}");
                    ev.branch = name;
                }
            }
        }
        EventType::PullRequest => {
            ev.r#type = "pull_request".into();
            ev.r#ref = "refs/pull/1/head".into();
            ev.pull_request = MessageField::some(ir::PullRequest {
                number: 1,
                base_branch: a.base.clone(),
                head_branch: name,
                from_fork: a.from_fork,
                ..Default::default()
            });
        }
    }
    if let Some(s) = &a.schedule {
        if !matches!(a.event, EventType::Schedule) {
            return Err(anyhow::anyhow!("plan: --schedule needs --event schedule"));
        }
        ev.name = s.clone();
    }
    ev.changed_files = match (&a.changed, a.event) {
        (Some(list), _) => list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        (None, EventType::PullRequest) => {
            git(&["diff", "--name-only", &format!("{}...HEAD", a.base)])
                .map(|out| out.lines().map(String::from).collect())
                .unwrap_or_default()
        }
        (None, _) => Vec::new(),
    };
    Ok(ev)
}

/// The default branch of the `origin` remote, as the local clone last saw
/// it, or "main".
fn default_branch() -> String {
    git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .and_then(|r| r.strip_prefix("origin/").map(String::from))
        .unwrap_or_else(|| "main".into())
}

/// Runs git and returns its trimmed output, or `None` if it fails.
pub(crate) fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}
