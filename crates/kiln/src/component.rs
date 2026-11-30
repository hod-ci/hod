//! `kiln component`: start a step component, and run its examples
//! (docs/design/components.md).

use anyhow::Context as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueEnum};
use kiln_engine::Options;
use kiln_executor::Docker;
use kiln_pipeline::ir;
use yaml_rust2::{Yaml, YamlLoader};

use crate::Result;
use crate::console::Console;
use crate::local::secrets;

#[derive(Subcommand)]
pub(crate) enum ComponentCmd {
    /// Write a new component: a component.yaml with an example, and an
    /// entrypoint script
    #[command(after_help = "Examples:
  kiln component init .kiln/components/setup-tool
  kiln component init .kiln/components/notify --runs container")]
    Init(InitArgs),
    /// Run a component's examples (`examples:` in its component.yaml) on
    /// this machine, and check the outputs and exports they expect
    #[command(after_help = "Examples:
  kiln component test .kiln/components/setup-tool
  kiln component test .kiln/components/notify --secret SLACK_TOKEN=env:SLACK_TOKEN")]
    Test(TestArgs),
    /// Publish a component to an OCI registry, signed with a P-256 key
    /// (docs/design/components.md, section 8)
    #[command(after_help = "Examples:
  kiln component publish components/setup-go --to ghcr.io/acme/components/setup-go:1.2.0 --key signing.pem
  kiln component publish . --to localhost:5000/tools/notify:0.1.0 --no-sign

The key is a P-256 key in PEM (openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256).
For a keyless signature, publish with --no-sign from GitHub or GitLab CI and run
`cosign sign` (v3) on the printed digest. Credentials come from ~/.docker/config.json
(without credential helpers), or KILN_REGISTRY_AUTH=user:token for the --to registry.")]
    Publish(PublishArgs),
    /// Resolve the published components the pipeline uses and write
    /// kiln.lock: the highest version in each range that is signed and, for
    /// third-party components, 3 days old
    #[command(after_help = "Examples:
  kiln component update
  kiln component update kiln/setup-go@v1
  kiln component update ghcr.io/acme/deploy@v3 --signer keyless:https://token.actions.githubusercontent.com=https://github.com/acme/*/.github/workflows/release.yml@refs/tags/*
  kiln component update --now --reason \"CVE-2026-1234 fix\"
  kiln component update --verify      in CI: fail if kiln.lock isn't current

A locked version whose tag now points at another digest is refused: a moved
tag is a probable compromise, not an update.")]
    Update(crate::api::WithServer<crate::components::UpdateArgs>),
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Runs {
    /// Inside the job's container, so it can change the job (setup, auth)
    Job,
    /// In a container of its own, out of reach of the job's other steps
    Container,
}

#[derive(Args)]
pub(crate) struct InitArgs {
    /// The component's directory, in the repository
    dir: PathBuf,
    /// How it runs
    #[arg(long, value_enum, default_value = "job")]
    runs: Runs,
}

#[derive(Args)]
pub(crate) struct TestArgs {
    /// The component's directory, in the repository
    #[arg(default_value = ".")]
    dir: PathBuf,
    /// The image the example jobs run in
    #[arg(long, value_name = "IMAGE", default_value = "debian:12-slim")]
    image: String,
    /// Docker network for the containers, e.g. `host`
    #[arg(long, value_name = "NAME")]
    network: Option<String>,
    /// Where a secret the component needs comes from: NAME=env:VAR,
    /// NAME=file:PATH or NAME=cmd:COMMAND; repeat for several
    #[arg(long = "secret", value_name = "NAME=SOURCE", value_parser = secrets::parse)]
    secrets: Vec<secrets::SecretArg>,
}

#[derive(Args)]
pub(crate) struct PublishArgs {
    /// The component's directory, in the repository
    #[arg(default_value = ".")]
    dir: PathBuf,
    /// Where to publish: a repository with its registry host, and an exact
    /// semver version
    #[arg(long, value_name = "REPOSITORY:VERSION")]
    to: String,
    /// A P-256 private key in PEM to sign with
    #[arg(
        long,
        value_name = "FILE",
        required_unless_present = "no_sign",
        conflicts_with = "no_sign"
    )]
    key: Option<PathBuf>,
    /// Publish without a signature (for cosign sign, or a source policy
    /// allows unsigned)
    #[arg(long)]
    no_sign: bool,
}

pub(crate) fn run(cmd: ComponentCmd) -> Result<ExitCode> {
    match cmd {
        ComponentCmd::Init(args) => init(&args),
        ComponentCmd::Test(args) => test(args),
        ComponentCmd::Publish(args) => {
            crate::publish::run(&args.dir, &args.to, args.key.as_deref())
        }
        ComponentCmd::Update(a) => crate::components::update_cmd(a),
    }
}

/// The component's directory, the repository it's in, and its path there.
pub(crate) fn locate(dir: &Path) -> Result<(PathBuf, PathBuf, String)> {
    let dir = dir
        .canonicalize()
        .with_context(|| dir.display().to_string())?;
    let root = kiln_git::Local::discover(&dir)
        .and_then(|l| l.toplevel())
        .or_else(|| dir.parent().map(Path::to_path_buf))
        .ok_or_else(|| anyhow::anyhow!("the component's directory has no parent"))?
        .canonicalize()?;
    let rel = dir
        .strip_prefix(&root)
        .map_err(|_| {
            anyhow::anyhow!(
                "{} isn't in the repository at {}",
                dir.display(),
                root.display()
            )
        })?
        .to_string_lossy()
        .into_owned();
    Ok((dir, root, rel))
}

fn init(args: &InitArgs) -> Result<ExitCode> {
    let manifest = args.dir.join("component.yaml");
    if manifest.exists() {
        return Err(anyhow::anyhow!("{} already exists", manifest.display()));
    }
    let name = args
        .dir
        .file_name()
        .map_or_else(|| "component".into(), |n| n.to_string_lossy().into_owned());
    let runs = match args.runs {
        Runs::Job => "runs: job                  # inside the job; can export PATH and env".to_string(),
        Runs::Container => "runs: container            # a container of its own\nimage: alpine:3.22         # a prebuilt image that has sh; pin a digest".to_string(),
    };
    std::fs::create_dir_all(&args.dir)?;
    std::fs::write(
        &manifest,
        format!(
            "# A Kiln step component: docs/design/components.md
name: {name}
description: Says hello
{runs}
entrypoint: run.sh
shell: sh
inputs:
  greeting: {{type: string, default: hello}}
outputs:
  message: string
examples:                  # kiln component test {dir}
  - with: {{greeting: hi}}
    expect:
      outputs: {{message: hi world}}
",
            dir = args.dir.display()
        ),
    )?;
    std::fs::write(
        args.dir.join("run.sh"),
        "# Inputs: $KILN_INPUT_<NAME>, files in $KILN_INPUTS, and $KILN_INPUTS.json.
# Outputs: one file each in $KILN_OUTPUTS. Exports: JSON lines in $KILN_EXPORTS.
printf '%s world' \"$KILN_INPUT_GREETING\" >\"$KILN_OUTPUTS/message\"
",
    )?;
    println!(
        "wrote {} and {}",
        manifest.display(),
        args.dir.join("run.sh").display()
    );
    Ok(ExitCode::SUCCESS)
}

/// One example: its inputs, and what it expects.
struct Example {
    with: serde_json::Map<String, serde_json::Value>,
    outputs: Vec<(String, Yaml)>,
    exports: Vec<(String, Yaml)>,
}

fn test(args: TestArgs) -> Result<ExitCode> {
    let (dir, root, rel) = locate(&args.dir)?;
    let path = dir.join("component.yaml");
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let docs = YamlLoader::load_from_str(&text).with_context(|| path.display().to_string())?;
    let m = docs
        .first()
        .ok_or_else(|| anyhow::anyhow!("component.yaml is empty"))?;
    let examples = examples(m)?;
    if examples.is_empty() {
        return Err(anyhow::anyhow!("{}: no examples: to run", path.display()));
    }
    let pipeline_src = pipeline(m, &rel, &args.image, &examples);
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)?;
    let files = kiln_pipeline::FsFiles::new(&root);
    let shown = format!("{rel}/component.yaml (examples)");
    let pipeline =
        match kiln_pipeline::compile_with_files(&shown, &pipeline_src, &files, &mut checker) {
            Ok(p) => p,
            Err(d) => {
                eprintln!("{d}");
                return Ok(ExitCode::FAILURE);
            }
        };

    let event = ir::Event {
        r#type: "manual".into(),
        ..Default::default()
    };
    // The example jobs need the component only, not the whole repository.
    let only = kiln_engine::Source::from_dir(&dir)?;
    let source = kiln_engine::Source {
        root: root.clone(),
        files: only.files.iter().map(|f| Path::new(&rel).join(f)).collect(),
        git_dir: None,
    };
    let state = kiln_cel::cache_dir()
        .ok_or_else(|| anyhow::anyhow!("no cache directory: set KILN_CACHE_DIR"))?;
    let mut opts = Options::new(source, state);
    opts.default_image = args.image;
    opts.docker = Arc::new(Docker::new().with_network(args.network));
    // An example checks what the component does, not a cached result.
    opts.use_cache = false;
    let granted = kiln_engine::granted_secrets(&pipeline, &event, None)?;
    opts.secrets = secrets::resolve(&args.secrets, &granted, crate::context::interactive())?;
    opts.hide_env = secrets::env_sources(&args.secrets);
    kiln_executor::signals::on_interrupt(opts.cancel.clone(), Docker::new(), true, None)?;

    let names: Vec<String> = pipeline.ir.jobs.iter().map(|j| j.name.clone()).collect();
    let console = Arc::new(Console::new(&names));
    let report = kiln_engine::run(&pipeline, &event, &opts, console.clone())?;
    console.summary(&report);

    let types = output_types(m);
    let mut failed = 0;
    for (i, ex) in examples.iter().enumerate() {
        let job = format!("example-{}", i + 1);
        let Some(r) = report.job(&job) else {
            failed += 1;
            println!("{job}: didn't run");
            continue;
        };
        let mut problems = Vec::new();
        if r.result != kiln_engine::JobResult::Success {
            problems.push(format!("ended with {}: {}", r.result.as_str(), r.reason));
        } else {
            for (name, want) in &ex.outputs {
                let ty = types
                    .iter()
                    .find(|(n, _)| n == name)
                    .map_or("string", |(_, t)| t);
                check(
                    &mut problems,
                    &format!("output {name}"),
                    want,
                    ty,
                    r.outputs.get(name),
                );
            }
            for (k, (name, want)) in ex.exports.iter().enumerate() {
                let got = r.outputs.get(&format!("kiln_export_{k}"));
                check(
                    &mut problems,
                    &format!("export {name}"),
                    want,
                    "string",
                    got,
                );
            }
        }
        if problems.is_empty() {
            println!("{job}: ok");
        } else {
            failed += 1;
            for p in problems {
                println!("{job}: {p}");
            }
        }
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Records a problem when `got` isn't the `want` of type `ty`.
fn check(
    problems: &mut Vec<String>,
    what: &str,
    want: &Yaml,
    ty: &str,
    got: Option<&ir::OutputValue>,
) {
    let text = match want {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        Yaml::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|i| serde_json::Value::String(scalar(i)))
                .collect(),
        )
        .to_string(),
        _ => String::new(),
    };
    let want = match kiln_pipeline::outputs::parse(ty, text.as_bytes()) {
        Ok(v) => v,
        Err(e) => {
            problems.push(format!("{what}: the expected {text:?} isn't a {ty}: {e}"));
            return;
        }
    };
    match got {
        Some(g) if *g == want => {}
        Some(g) => problems.push(format!(
            "{what}: expected {}, got {}",
            kiln_pipeline::outputs::to_json(&want),
            kiln_pipeline::outputs::to_json(g)
        )),
        None => problems.push(format!("{what}: expected {text:?}, got nothing")),
    }
}

fn scalar(y: &Yaml) -> String {
    match y {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

/// The value as JSON, which is also YAML, for `with:`.
fn json(y: &Yaml) -> serde_json::Value {
    match y {
        Yaml::Array(items) => serde_json::Value::Array(items.iter().map(json).collect()),
        Yaml::Hash(h) => {
            serde_json::Value::Object(h.iter().map(|(k, v)| (scalar(k), json(v))).collect())
        }
        Yaml::Null | Yaml::BadValue => serde_json::Value::Null,
        other => serde_json::Value::String(scalar(other)),
    }
}

fn examples(m: &Yaml) -> Result<Vec<Example>> {
    let mut out = Vec::new();
    let Some(list) = m["examples"].as_vec() else {
        return Ok(out);
    };
    for (i, e) in list.iter().enumerate() {
        let pairs = |y: &Yaml| -> Vec<(String, Yaml)> {
            y.as_hash()
                .map(|h| h.iter().map(|(k, v)| (scalar(k), v.clone())).collect())
                .unwrap_or_default()
        };
        let with = match json(&e["with"]) {
            serde_json::Value::Object(m) => m,
            serde_json::Value::Null => serde_json::Map::new(),
            _ => {
                return Err(anyhow::anyhow!(
                    "examples: {}: with must be a mapping",
                    i + 1
                ));
            }
        };
        out.push(Example {
            with,
            outputs: pairs(&e["expect"]["outputs"]),
            exports: pairs(&e["expect"]["exports"]),
        });
    }
    Ok(out)
}

/// The component's outputs and their types.
fn output_types(m: &Yaml) -> Vec<(String, String)> {
    m["outputs"]
        .as_hash()
        .map(|h| h.iter().map(|(k, v)| (scalar(k), scalar(v))).collect())
        .unwrap_or_default()
}

/// A pipeline with one job per example: a step that uses the component,
/// re-declaring its outputs for the job, and one that writes the variables
/// the example expects exported to outputs.
fn pipeline(m: &Yaml, rel: &str, image: &str, examples: &[Example]) -> String {
    let outputs = output_types(m);
    let secrets: Vec<String> = m["needs"]["secrets"]
        .as_vec()
        .map(|v| v.iter().map(scalar).collect())
        .unwrap_or_default();
    let mut s = String::from("version: 0\non: [push]\njobs:\n");
    for (i, ex) in examples.iter().enumerate() {
        s.push_str(&format!(
            "  example-{}:\n    image: {}\n    steps:\n      - id: c\n        uses: ./{rel}\n        with: {}\n",
            i + 1,
            serde_json::Value::String(image.into()),
            serde_json::Value::Object(ex.with.clone()),
        ));
        if !secrets.is_empty() {
            s.push_str(&format!(
                "        secrets: {}\n",
                serde_json::to_string(&secrets).unwrap_or_default()
            ));
        }
        if !outputs.is_empty() {
            let decl: serde_json::Map<String, serde_json::Value> = outputs
                .iter()
                .map(|(n, t)| (n.clone(), serde_json::Value::String(t.clone())))
                .collect();
            s.push_str(&format!(
                "        outputs: {}\n",
                serde_json::Value::Object(decl)
            ));
        }
        if !ex.exports.is_empty() {
            let mut script = String::new();
            let mut decl = serde_json::Map::new();
            for (k, (name, _)) in ex.exports.iter().enumerate() {
                script.push_str(&format!(
                    "printf '%s' \"${{{name}-}}\" >\"$KILN_OUTPUTS/kiln_export_{k}\"; "
                ));
                decl.insert(format!("kiln_export_{k}"), "string".into());
            }
            s.push_str(&format!(
                "      - name: exports\n        run: {}\n        outputs: {}\n",
                serde_json::Value::String(script),
                serde_json::Value::Object(decl)
            ));
        }
    }
    s
}
