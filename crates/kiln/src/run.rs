//! `kiln run`: runs a pipeline on this machine.

use anyhow::Context as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use kiln_engine::{Options, Source};
use kiln_executor::Docker;

use crate::console::Console;
use crate::{EventArgs, FileArg, Result, event, git, load};

mod identity;
pub(crate) mod secrets;

/// How many old run directories (logs, files) to keep.
const KEEP_RUNS: usize = 20;

#[derive(Args)]
pub(crate) struct RunArgs {
    #[command(flatten)]
    file: FileArg,
    #[command(flatten)]
    event: EventArgs,
    /// Run only this job and the jobs it needs; repeat for several
    #[arg(long = "job", value_name = "NAME")]
    jobs: Vec<String>,
    /// How many jobs run at once [default: the number of CPUs, up to 4]
    #[arg(short = 'j', long, value_name = "N")]
    parallel: Option<usize>,
    /// Run every step: don't use or fill the step cache
    #[arg(long)]
    no_cache: bool,
    /// Keep job workspaces in the run directory, for debugging
    #[arg(long)]
    keep_workspaces: bool,
    /// Copy each job's `files:` into DIR/<job>/, and its `outputs:` into
    /// DIR/<job>.outputs.json, when the run ends
    #[arg(long, value_name = "DIR")]
    files: Option<PathBuf>,
    /// Image for jobs without `image:` (that don't target macOS or Windows)
    #[arg(long, value_name = "IMAGE", default_value = "debian:12-slim")]
    default_image: String,
    /// Docker network for job containers, e.g. `host` when containers on the
    /// default bridge network can't reach the internet
    #[arg(long, value_name = "NAME")]
    network: Option<String>,
    /// Image of the Docker daemon that `docker: true` jobs get
    #[arg(long, value_name = "IMAGE", env = "KILN_DIND_IMAGE", default_value = kiln_executor::DIND_IMAGE)]
    dind_image: String,
    /// Where a secret the pipeline grants comes from: NAME=env:VAR,
    /// NAME=file:PATH or NAME=cmd:COMMAND; repeat for several. A granted
    /// secret without one is asked for on a terminal. Values must be 8
    /// bytes or more, to be masked in the logs
    #[arg(long = "secret", value_name = "NAME=SOURCE", value_parser = secrets::parse)]
    secrets: Vec<secrets::SecretArg>,
    /// Where an OIDC token a step is granted with `identity:` comes from:
    /// NAME=cmd:COMMAND, run again before the token expires, or
    /// NAME=file:PATH, read again; NAME is the grant's name, `token` by
    /// default. Nothing signs tokens locally, so every grant needs one
    #[arg(long = "identity", value_name = "NAME=SOURCE", value_parser = identity::parse)]
    identities: Vec<identity::IdentityArg>,
    /// Print services' output as it comes. Without it, a service's last
    /// lines are printed when its job fails; all of it is in the run's logs
    #[arg(long)]
    service_logs: bool,
}

pub(crate) fn run(args: RunArgs) -> Result<ExitCode> {
    let (path, compiled) = load(&args.file)?;
    let Some(pipeline) = compiled else {
        return Ok(ExitCode::FAILURE);
    };
    let event = event(&args.event)?;

    let root = project_root(&path);
    let (source, from_git) = source(&root)?;
    if let Some(dir) = &args.files {
        check_files_dir(&root, dir, from_git)?;
    }
    let state = kiln_cel::cache_dir()
        .ok_or_else(|| anyhow::anyhow!("no cache directory: set KILN_CACHE_DIR"))?;
    // Before anything can fail: the host secrets that killed runs left go
    // now, not only once this run gets to its end.
    kiln_engine::prune_runs(&state, KEEP_RUNS);
    let mut opts = Options::new(source, state.clone());
    let src = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    opts.published = crate::components::published(&root, &src)?.1;
    opts.default_image = args.default_image;
    opts.docker = Arc::new(
        Docker::new()
            .with_network(args.network)
            .with_dind_image(Some(args.dind_image)),
    );
    opts.use_cache = !args.no_cache;
    opts.keep_workspaces = args.keep_workspaces;
    if let Some(n) = args.parallel {
        opts.parallelism = n.max(1);
    }
    if !args.jobs.is_empty() {
        opts.only = Some(args.jobs);
    }
    let granted = kiln_engine::granted_secrets(&pipeline, &event, opts.only.as_deref())?;
    opts.secrets = secrets::resolve(&args.secrets, &granted, crate::context::interactive())?;
    opts.hide_env = secrets::env_sources(&args.secrets);
    let granted = kiln_engine::granted_identities(&pipeline, &event, opts.only.as_deref())?;
    opts.identities = identity::resolve(&args.identities, &granted)?
        .map(|i| Arc::new(i) as Arc<dyn kiln_engine::Identities>);

    let needs_docker = pipeline
        .ir
        .jobs
        .iter()
        .any(|j| j.image.is_set() || !j.runs_on.iter().any(|l| l == "macos" || l == "windows"));
    if needs_docker && !Docker::new().available() {
        return Err(anyhow::anyhow!(
            "Docker isn't available. kiln run needs it for jobs with an image, and for jobs \
                    without runs-on macos or windows (they use --default-image). Start Docker and retry."
        ));
    }

    if needs_docker {
        // What earlier runs left when they were killed (a second Ctrl-C).
        let n = Docker::new().remove_orphans();
        if n > 0 {
            eprintln!("kiln: removed {n} containers, networks or volumes that killed runs left");
        }
    }
    kiln_executor::signals::on_interrupt(opts.cancel.clone(), Docker::new(), true)?;

    let names: Vec<String> = pipeline.ir.jobs.iter().map(|j| j.name.clone()).collect();
    let console = Arc::new(Console::new(&names).with_service_logs(args.service_logs));
    let report = kiln_engine::run(&pipeline, &event, &opts, console.clone())?;
    console.summary(&report);
    if let Some(dir) = &args.files {
        copy_files(&report, dir)?;
    }
    kiln_engine::prune_runs(&state, KEEP_RUNS);
    // After the run, so the entries it used count as just used.
    kiln_engine::prune_caches(&state);
    Ok(if report.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Copies the files of the run's jobs into `dir/<job>/`, and writes their
/// outputs to `dir/<job>.outputs.json`, replacing what an earlier run left
/// there for the same job. Jobs that stored no files or outputs (they
/// declare none, or didn't succeed) are left out.
fn copy_files(report: &kiln_engine::RunReport, dir: &Path) -> Result<()> {
    let mut copied = 0;
    for job in &report.jobs {
        let path = kiln_pipeline::path_name(&job.name);
        let json = dir.join(format!("{path}.outputs.json"));
        let _ = std::fs::remove_file(&json);
        if !job.outputs.is_empty() {
            let values: serde_json::Map<String, serde_json::Value> = job
                .outputs
                .iter()
                .map(|(k, v)| (k.clone(), kiln_pipeline::outputs::to_json(v)))
                .collect();
            std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
            let text = serde_json::to_string_pretty(&values)? + "\n";
            std::fs::write(&json, text).with_context(|| json.display().to_string())?;
            copied += 1;
        }
        let from = report.dir.join("files").join(&path);
        if !from.is_dir() {
            continue;
        }
        let to = dir.join(&path);
        if to.exists() {
            std::fs::remove_dir_all(&to).with_context(|| to.display().to_string())?;
        }
        kiln_engine::copy_entry(&from, &to)
            .with_context(|| format!("copying the files of {} to {}", job.name, to.display()))?;
        copied += 1;
    }
    if copied > 0 {
        println!("files: {}", dir.display());
    }
    Ok(())
}

/// The project a pipeline belongs to: `<dir>` for `<dir>/.kiln/pipeline.yaml`,
/// else the git top level of the pipeline's directory, else that directory.
pub(crate) fn project_root(pipeline: &Path) -> PathBuf {
    let path = pipeline
        .canonicalize()
        .unwrap_or_else(|_| pipeline.to_path_buf());
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if dir.file_name().is_some_and(|n| n == ".kiln") {
        return dir.parent().map_or(dir.clone(), Path::to_path_buf);
    }
    git(&["-C", &dir.to_string_lossy(), "rev-parse", "--show-toplevel"]).map_or(dir, PathBuf::from)
}

/// Refuses a `--files` directory that the next run would copy as part of
/// the project, or whose `<job>` directories could be the user's own: one
/// inside the project, unless git ignores it (`out/` in `.gitignore`).
fn check_files_dir(root: &Path, dir: &Path, from_git: bool) -> Result<()> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let abs = absolute(dir)?;
    if !abs.starts_with(&root) {
        return Ok(());
    }
    // With a trailing slash too: `out/` in .gitignore only matches
    // directories, and the directory may not exist yet.
    let mut as_dir = abs.clone().into_os_string();
    as_dir.push("/");
    let ignored = from_git
        && abs != root
        && std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["check-ignore", "--"])
            .arg(&abs)
            .arg(&as_dir)
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    if ignored {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "--files {}: that is inside the project ({}), where a job's files could replace your own. \
         Pick a directory outside it, or one that .gitignore ignores (such as out/).",
        dir.display(),
        root.display()
    ))
}

/// `path` made absolute, with symlinks resolved as far as it exists.
fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::env::current_dir()?.join(path);
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(parent) = existing.parent() else {
            break;
        };
        rest.push(existing.file_name().unwrap_or_default().to_os_string());
        existing = parent;
    }
    let mut abs = existing.canonicalize()?;
    for part in rest.into_iter().rev() {
        if part == ".." {
            abs.pop();
        } else if part != "." && !part.is_empty() {
            abs.push(part);
        }
    }
    Ok(abs)
}

/// The files of the project at `root`: git's view (tracked and untracked but
/// not ignored) when `root` is in a repository, else every file, and whether
/// git listed them. `.git` is only mounted when `root` is the repository's
/// top level.
fn source(root: &Path) -> Result<(Source, bool)> {
    let top = git(&[
        "-C",
        &root.to_string_lossy(),
        "rev-parse",
        "--show-toplevel",
    ])
    .map(PathBuf::from);
    let Some(top) = top else {
        return Ok((Source::from_dir(root)?, false));
    };
    let mut source = Source::from_git(root)?;
    if source.files.is_empty() {
        // The project is ignored by the enclosing repository (e.g. under target/).
        return Ok((Source::from_dir(root)?, false));
    }
    if top.canonicalize().ok() != root.canonicalize().ok() {
        source.git_dir = None;
    }
    Ok((source, true))
}
