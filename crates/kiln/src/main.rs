//! The kiln binary: the Kiln CLI and the runner (`kiln runner`, ADR-0007).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use buffa::MessageField;
use clap::{Args, Parser, Subcommand, ValueEnum};
use kiln_pipeline::{Pipeline, ir};

mod cancel;
mod client;
mod config;
mod console;
mod context;
mod github;
mod login;
mod output;
mod run;
mod runner;
mod tls;
mod view;

/// Version, from KILN_VERSION at build time (set by Kiln's own pipeline).
const VERSION: &str = match option_env!("KILN_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Default pipeline file, relative to the repository root.
const DEFAULT_FILE: &str = ".kiln/pipeline.yaml";

#[derive(Parser)]
#[command(name = "kiln", version = VERSION, about = "Kiln CI: validate, plan and run pipelines")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
    #[command(flatten)]
    server: client::ServerArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compile a pipeline and report problems
    Validate(FileArg),
    /// Show what a pipeline would do for an event, without running it
    Plan(PlanArgs),
    /// Run a pipeline on this machine, in Docker containers
    Run(run::RunArgs),
    /// Print the compiled pipeline IR (kiln.v1.Pipeline) as JSON
    Compile(FileArg),
    /// Save a server and its admin token, so other commands need neither
    Login(login::LoginArgs),
    /// Forget a saved server and its token
    Logout(login::LogoutArgs),
    /// List, follow, trigger, rerun and cancel a server's runs
    Runs(client::RunsCmd),
    /// Print a run's job logs; -f follows them (kiln runs logs)
    Logs(client::LogsArgs),
    /// Follow a run until it ends, then exit with its result (kiln runs watch)
    Watch(view::WatchArgs),
    /// Show a run's jobs and why the failed ones failed (kiln runs view)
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
    Webhooks(client::WebhooksCmd),
    /// Print the version
    Version,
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
    /// Also show what cache presets expand to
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
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum EventType {
    Push,
    PullRequest,
    Tag,
    Manual,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command, &cli.server) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("kiln: {e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn run(cmd: Cmd, server: &client::ServerArgs) -> Result<ExitCode> {
    match cmd {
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
        Cmd::Login(args) => login::login(args, server),
        Cmd::Logout(args) => login::logout(args),
        Cmd::Runs(cmd) => client::runs_cmd(cmd, server),
        Cmd::Logs(args) => client::logs(args, server),
        Cmd::Watch(args) => view::watch(args, server),
        Cmd::View(args) => view::view(args, server),
        Cmd::Runner(cmd) => runner::run(cmd, server),
        Cmd::Github(cmd) => github::run(cmd, server),
        Cmd::Webhooks(cmd) => client::webhooks(cmd, server),
    }
}

/// The event from `--event-file`, or from the flags and local git state.
pub(crate) fn event(args: &EventArgs) -> Result<ir::Event> {
    let mut ev = match &args.event_file {
        Some(path) => {
            let data =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            serde_json::from_str::<ir::Event>(&data)
                .map_err(|e| format!("{}: {e}", path.display()))?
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
        None => find_default().ok_or_else(|| {
            format!(
                "no {DEFAULT_FILE} in the current directory or the repository root; pass --file"
            )
        })?,
    };
    let src = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)?;
    let shown = path.to_string_lossy().into_owned();
    match kiln_pipeline::compile(&shown, &src, &mut checker) {
        Ok(p) => Ok((path, Some(p))),
        Err(diags) => {
            eprintln!("{diags}");
            let n = diags.items.len();
            eprintln!("{shown}: {n} problem{}", if n == 1 { "" } else { "s" });
            Ok((path, None))
        }
    }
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
        (None, EventType::Tag) => return Err("plan: --event tag needs --ref <tag>".into()),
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
