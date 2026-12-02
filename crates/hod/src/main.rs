//! The hod binary: the Hod CLI. `hod runner start` finds or installs the
//! `hod-runner` binary and hands over to it (ADR-0007).

use anyhow::Context as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use buffa::MessageField;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use hod_pipeline::{Pipeline, ir};

use api::{ServerGroup, WithServer};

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
mod local;
mod login;
mod logs;
mod output;
mod publish;
mod runner;
mod runner_tokens;
mod runs;
mod schedules;
mod secrets;
mod tokens;
mod ui;
mod view;

/// Version, from HOD_VERSION at build time (set by Hod's own pipeline).
const VERSION: &str = match option_env!("HOD_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Default pipeline file, relative to the repository root.
const DEFAULT_FILE: &str = ".hod/pipeline.yaml";

#[derive(Parser)]
#[command(name = "hod", version = VERSION, about = "Hod CI: validate, plan and run pipelines")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compile a pipeline and report problems; -o json prints the compiled
    /// pipeline (hod.v1.Pipeline)
    #[command(after_help = "Examples:
  hod validate
  hod validate -o json | jq '.jobs[].name'")]
    Validate(ValidateArgs),
    /// Show what a pipeline would do for an event, without running it
    #[command(after_help = "Examples:
  hod plan                                     a push of this branch
  hod plan --event pull_request --base main    a pull request into main
  hod plan --event tag --ref v1.2.0 --expand   a tag, with cache presets and templates expanded")]
    Plan(PlanArgs),
    /// Print a file's JSON Schema, for editors to complete and check it
    #[command(after_help = "Examples:
  hod schema pipeline > .hod/pipeline.schema.json
      then start .hod/pipeline.yaml with
      # yaml-language-server: $schema=pipeline.schema.json
  hod schema jobs > .hod/jobs.schema.json
      for the job group files under .hod/jobs/")]
    Schema(SchemaArgs),
    /// Run a pipeline on this machine, in Docker containers: `hod local
    /// run`
    #[command(subcommand)]
    Local(local::LocalCmd),

    /// Log in to a server through the browser and save a personal token,
    /// so other commands need neither --server nor HOD_TOKEN
    #[command(after_help = "Examples:
  hod login https://ci.example.com                     approve a token in the browser
  hod login https://ci.example.com --org beta --role read
  echo \"$TOKEN\" | hod login https://ci.example.com --with-token")]
    Login(WithServer<login::LoginArgs>),
    /// Forget a saved server and revoke its personal tokens
    Logout(login::LogoutArgs),
    /// Personal tokens: create one through the browser, list and revoke
    /// them
    Token(ServerGroup<tokens::TokenCmd>),
    /// Open the server's web UI in a browser, already signed in
    Ui(WithServer<ui::UiArgs>),
    /// List, follow, trigger, rerun and cancel a server's runs
    #[command(
        arg_required_else_help = true,
        after_help = "To run the pipeline on this machine instead: hod local run"
    )]
    Run(ServerGroup<runs::RunsSub>),
    // `logs`, `watch` and `view` are short for `hod run …`, whose about
    // and examples they take (help::short_forms).
    Logs(WithServer<logs::LogsArgs>),
    Watch(WithServer<view::WatchArgs>),
    View(WithServer<view::ViewArgs>),
    /// Run jobs for a server, and manage runner registration tokens
    Runner(ServerGroup<runner::RunnerCmd>),
    /// Connect a Hod server to GitHub: `hod github setup` registers its
    /// GitHub App
    Github(ServerGroup<github::GithubCmd>),
    /// See the webhook deliveries a server received
    Webhook(ServerGroup<deliveries::WebhooksCmd>),
    /// Run a project's pipeline on a cron: create, list, pause and run
    /// schedules
    Schedule(ServerGroup<schedules::SchedulesCmd>),
    /// Store secrets on a server for pipelines to use: set, list and
    /// delete them; values are never shown
    Secret(ServerGroup<secrets::SecretsCmd>),
    /// Write, test and publish step components, and lock the published ones
    /// a pipeline uses (hod.lock)
    #[command(subcommand)]
    Component(component::ComponentCmd),
    /// Print the line that turns on shell completion, with run numbers and
    /// job names from the server
    #[command(after_help = "Examples:
  source <(hod completion bash)    try it in this shell
  hod completion zsh >> ~/.zshrc   for every new shell")]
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
    /// Pipeline file [default: .hod/pipeline.yaml in the current directory or the repository root]
    #[arg(short, long, value_name = "FILE")]
    file: Option<PathBuf>,
}

#[derive(Args)]
struct ValidateArgs {
    #[command(flatten)]
    file: FileArg,
    #[command(flatten)]
    output: output::OutputArg,
}

#[derive(Args)]
struct SchemaArgs {
    /// Which file's schema
    #[arg(value_enum)]
    file: SchemaFile,
}

#[derive(Clone, Copy, ValueEnum)]
enum SchemaFile {
    /// .hod/pipeline.yaml
    Pipeline,
    /// A job group's file, under .hod/jobs/
    Jobs,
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
    /// JSON file with a hod.v1.Event; overrides the event flags below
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

/// The command tree, as `hod` parses it and documents it.
fn cli_command() -> clap::Command {
    help::command(Cli::command())
}

fn main() -> ExitCode {
    // Before anything else: with COMPLETE set, the shell is asking for
    // completions (complete.rs).
    clap_complete::CompleteEnv::with_factory(cli_command).complete();
    let matches = cli_command()
        .try_get_matches()
        .unwrap_or_else(|e| usage_error(e));
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.format(&mut cli_command()).exit(),
    };
    match run(cli.command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hod: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Prints a usage error and exits. `hod run` was the local run before it
/// moved to `hod local run`, so a local run's flags given to `hod run`
/// get a pointer there.
fn usage_error(e: clap::Error) -> ! {
    use clap::error::ErrorKind;
    if !e.use_stderr() {
        e.exit(); // --help and --version
    }
    let _ = e.print();
    // `args_os`: `args` panics on an argument that isn't UTF-8.
    let mut args = std::env::args_os().skip(1);
    let on_run = args.next().is_some_and(|a| a == "run");
    // Only `hod run`'s own errors, not its subcommands' (`hod run list
    // --bogus`).
    let cmd = cli_command();
    let group = cmd.find_subcommand("run");
    let in_sub = args.any(|a| {
        a.to_str()
            .is_some_and(|a| group.is_some_and(|g| g.find_subcommand(a).is_some()))
    });
    if on_run
        && !in_sub
        && matches!(
            e.kind(),
            ErrorKind::UnknownArgument
                | ErrorKind::InvalidSubcommand
                // A bare `hod run` with HOD_SERVER set: clap counts the
                // variable as an argument, so it doesn't show help.
                | ErrorKind::MissingSubcommand
        )
    {
        eprintln!("\ntip: to run the pipeline on this machine, use hod local run");
    }
    std::process::exit(e.exit_code())
}

type Result<T> = anyhow::Result<T>;

fn run(cmd: Cmd) -> Result<ExitCode> {
    match cmd {
        Cmd::Completion(args) => complete::completion(args),
        Cmd::Docs(args) => help::docs(args, cli_command()),
        Cmd::Version => {
            println!("hod {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Validate(args) => {
            let (path, compiled) = load(&args.file)?;
            let Some(p) = compiled else {
                return Ok(ExitCode::FAILURE);
            };
            args.output.print(&p.ir, || {
                format!(
                    "{}: ok ({} jobs, {} expressions type-checked)\n",
                    path.display(),
                    p.ir.jobs.len(),
                    count_exprs(&p.ir)
                )
            })?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Plan(args) => {
            let (_, compiled) = load(&args.file)?;
            let Some(p) = compiled else {
                return Ok(ExitCode::FAILURE);
            };
            let mut plan = hod_pipeline::plan::plan(&p, &event(&args.event)?)?;
            plan.expand = args.expand;
            print!("{plan}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Schema(args) => {
            match args.file {
                SchemaFile::Pipeline => print!("{}", hod_pipeline::PIPELINE_SCHEMA),
                SchemaFile::Jobs => print!("{}", hod_pipeline::JOBS_SCHEMA),
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Local(cmd) => local::local(cmd),
        Cmd::Component(cmd) => component::run(cmd),

        Cmd::Login(a) => login::login(a.args, &a.server),
        Cmd::Logout(args) => login::logout(args),
        Cmd::Token(g) => tokens::run(g.cmd, &g.server),
        Cmd::Ui(a) => ui::ui(a.args, &a.server),
        Cmd::Run(g) => runs::runs_cmd(g.cmd, &g.server),
        Cmd::Logs(a) => logs::logs(a.args, &a.server),
        Cmd::Watch(a) => view::watch(a.args, &a.server),
        Cmd::View(a) => view::view(a.args, &a.server),
        Cmd::Runner(g) => runner::run(g.cmd, &g.server),
        Cmd::Github(g) => github::run(g.cmd, &g.server),
        Cmd::Webhook(g) => deliveries::webhooks(g.cmd, &g.server),
        Cmd::Schedule(g) => schedules::run(g.cmd, &g.server),
        Cmd::Secret(g) => secrets::run(g.cmd, &g.server),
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
    hod_pipeline::event::derive(&mut ev);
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
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET)?;
    let shown = path.to_string_lossy().into_owned();
    // Components (`uses: ./...`) are read from the same working tree;
    // published ones from the cache, fetched by the digests hod.lock pins.
    let root = local::project_root(&path);
    let files = hod_pipeline::FsFiles::new(&root);
    let (published, _) = components::published(&root, &src)?;
    match hod_pipeline::compile_with_published(&shown, &src, &files, &published, &mut checker) {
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
    let root = hod_git::Local::discover(Path::new("."))?.toplevel()?;
    let p = root.join(DEFAULT_FILE);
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
    let local = hod_git::Local::discover(Path::new("."));
    let local = local.as_ref();
    let mut ev = ir::Event {
        sha: local
            .and_then(hod_git::Local::head)
            .unwrap_or_else(|| "0".repeat(40)),
        actor: MessageField::some(ir::Actor {
            login: match local {
                Some(l) => l.user_name(),
                None => hod_git::Local::global_user_name(),
            }
            .unwrap_or_default(),
            ..Default::default()
        }),
        repository: MessageField::some(ir::Repository {
            default_branch: local
                .and_then(hod_git::Local::origin_default_branch)
                .unwrap_or_else(|| "main".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let name = match (&a.git_ref, a.event) {
        (Some(r), _) => r.clone(),
        (None, EventType::Tag) => {
            return Err(anyhow::anyhow!("plan: --event tag needs --ref <tag>"));
        }
        // As `git rev-parse --abbrev-ref HEAD`: "HEAD" when detached.
        (None, _) => match local {
            Some(l) => l.branch().unwrap_or_else(|| "HEAD".into()),
            None => String::new(),
        },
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
        (None, EventType::PullRequest) => local
            .and_then(|l| l.changed_since(&a.base))
            .unwrap_or_default(),
        (None, _) => Vec::new(),
    };
    Ok(ev)
}
