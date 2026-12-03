//! `hod secret`: a server's stored secrets (design/secrets.md,
//! section 4). Values are write-only: `set` sends one, and nothing ever
//! shows one. A value comes from a file, stdin or a prompt, never from an
//! argument, which shell history and `ps` would keep.

use anyhow::Context as _;
use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use hod_api::{Secret, SecretList, SecretValue, SetSecret, UpdateSecret};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::context;
use crate::output::{OutputArg, duration, table};

/// `hod secret`.
#[derive(Subcommand)]
pub(crate) enum SecretsCmd {
    /// List secrets, without values: what this checkout's project sees,
    /// or the whole org's
    List(ListArgs),
    /// Store a secret, or replace its value
    #[command(
        after_help = "The value is read from --file, else from stdin, else asked for:
  hod secret set NPM_TOKEN < token.txt
  gh auth token | hod secret set GH_TOKEN --org-wide
  hod secret set DEPLOY_KEY --file deploy_key --rule 'event.is_default_branch'

From stdin, one trailing newline is dropped; a --file is taken as it is.
A rule is CEL over the run's event; the secret is released only to runs it
holds for."
    )]
    Set(SetArgs),
    /// Change a secret's rule, keeping its value
    Edit(EditArgs),
    /// Delete a secret
    Delete(NameArgs),
}

/// Where a secret lives: a project, or the org.
#[derive(Args)]
pub(crate) struct ScopeArgs {
    /// The project [default: this checkout's project]
    #[arg(
        long,
        conflicts_with = "org_wide",
        add = ArgValueCandidates::new(crate::complete::projects)
    )]
    project: Option<String>,
    /// An org-wide secret, for every project that has none of the same name
    #[arg(long)]
    org_wide: bool,
}

/// A secret by name.
#[derive(Args)]
pub(crate) struct NameArgs {
    /// The secret's name, such as NPM_TOKEN
    #[arg(add = ArgValueCandidates::new(crate::complete::secrets))]
    name: String,
    #[command(flatten)]
    scope: ScopeArgs,
}

/// `hod secret list`.
#[derive(Args)]
pub(crate) struct ListArgs {
    /// What this project's runs see: its secrets and the org's [default:
    /// this checkout's project]
    #[arg(long, conflicts_with = "all", add = ArgValueCandidates::new(crate::complete::projects))]
    project: Option<String>,
    /// The whole org's secrets
    #[arg(long)]
    all: bool,
    #[command(flatten)]
    output: OutputArg,
}

/// `hod secret set`.
#[derive(Args)]
pub(crate) struct SetArgs {
    /// The secret's name, as pipelines grant it: secrets: [NAME]
    name: String,
    /// Read the value from this file, as it is
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
    /// Release it only to runs this CEL rule holds for, such as
    /// 'event.is_default_branch'; "" for none [default: the current rule]
    #[arg(long, value_name = "CEL")]
    rule: Option<String>,
    /// Release it only to steps running this published component (such as
    /// hod/deploy), with no env: or dir: of their own; repeat for several
    /// [default: the current ones]
    #[arg(
        long = "component",
        value_name = "NAME",
        conflicts_with = "no_components"
    )]
    components: Vec<String>,
    /// Release it to any step granted it again
    #[arg(long)]
    no_components: bool,
    /// With --component: steps get it only when their component's input
    /// NAME is exactly VALUE (such as registry=https://npm.acme.internal/);
    /// repeat for more inputs, or for more values of one. A component's
    /// destination inputs with no pin take only their default [default:
    /// the current pins, or none if --component names other components]
    #[arg(
        long = "with",
        value_name = "NAME=VALUE",
        requires = "components",
        conflicts_with = "no_with"
    )]
    with: Vec<String>,
    /// Remove the input pins
    #[arg(long)]
    no_with: bool,
    #[command(flatten)]
    scope: ScopeArgs,
    #[command(flatten)]
    output: OutputArg,
}

/// `hod secret edit`.
#[derive(Args)]
#[command(group = clap::ArgGroup::new("change").required(true).args(["rule", "no_rule"]))]
pub(crate) struct EditArgs {
    /// The secret's name
    #[arg(add = ArgValueCandidates::new(crate::complete::secrets))]
    name: String,
    /// The new rule: CEL over the run's event
    #[arg(long, value_name = "CEL")]
    rule: Option<String>,
    /// Remove the rule: release it to every run of its projects
    #[arg(long)]
    no_rule: bool,
    #[command(flatten)]
    scope: ScopeArgs,
    #[command(flatten)]
    output: OutputArg,
}

/// Runs `hod secret`.
pub(crate) fn run(cmd: SecretsCmd, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let now = OffsetDateTime::now_utc();
    match cmd {
        SecretsCmd::List(a) => {
            let project = if a.all {
                None
            } else {
                context::project(&api, &org, a.project.as_deref())?
            };
            let mut req = api.get(&format!("/orgs/{org}/secrets"));
            if let Some(p) = &project {
                req = req.query(&[("project", p)]);
            }
            let list: SecretList = api.send(req)?;
            a.output
                .print(&list, || show_list(&list.secrets, project.as_deref(), now))?;
        }
        SecretsCmd::Set(a) => {
            // Read the value before anything else can fail on the server.
            let value = read_value(&a.name, a.file.as_deref())?;
            let path = path(&api, &org, &a.scope, &a.name)?;
            let components = if a.no_components {
                Some(Vec::new())
            } else if a.components.is_empty() {
                None
            } else {
                Some(a.components)
            };
            let pins = if a.no_with {
                Some(BTreeMap::new())
            } else if a.with.is_empty() {
                None
            } else {
                Some(parse_pins(&a.with)?)
            };
            let resp = api.request(api.put(&path).json(&SetSecret {
                value,
                rule: a.rule,
                components,
                pins,
            }))?;
            let created = resp.status() == reqwest::StatusCode::CREATED;
            let s: Secret = resp.json()?;
            a.output.print(&s, || {
                format!(
                    "{} secret {} (version {})\n",
                    if created { "stored" } else { "replaced" },
                    label(&s),
                    s.version
                )
            })?;
        }
        SecretsCmd::Edit(a) => {
            let path = path(&api, &org, &a.scope, &a.name)?;
            let rule = if a.no_rule {
                String::new()
            } else {
                a.rule.unwrap_or_default()
            };
            let s: Secret = api.send(api.patch(&path).json(&UpdateSecret { rule }))?;
            a.output.print(&s, || {
                if s.rule.is_empty() {
                    format!("secret {} has no rule now\n", label(&s))
                } else {
                    format!("secret {} rule: {}\n", label(&s), s.rule)
                }
            })?;
        }
        SecretsCmd::Delete(a) => {
            let path = path(&api, &org, &a.scope, &a.name)?;
            api.request(api.delete(&path))?;
            eprintln!("deleted secret {}", a.name);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The value: from the file as it is, else stdin without one trailing
/// newline, else a prompt (twice, to catch typos).
fn read_value(name: &str, file: Option<&std::path::Path>) -> Result<SecretValue> {
    if let Some(path) = file {
        let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
        let text = String::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("{} isn't UTF-8 text", path.display()))?;
        return Ok(SecretValue::new(text));
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        let mut text = String::new();
        stdin
            .lock()
            .read_to_string(&mut text)
            .context("reading the value from stdin")?;
        if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
        return Ok(SecretValue::new(text));
    }
    if !std::io::stderr().is_terminal() {
        return Err(anyhow::anyhow!(
            "no value for {name}: pass --file, or pipe it to stdin"
        ));
    }
    let value = dialoguer::Password::new()
        .with_prompt(format!("Value of {name}"))
        .with_confirmation("Again", "the two didn't match")
        .interact()?;
    Ok(SecretValue::new(value))
}

/// The API path of one secret.
fn path(api: &Api, org: &str, scope: &ScopeArgs, name: &str) -> Result<String> {
    // Escaped: a name such as `A?x` or `A/../B` must not reach another
    // secret; the server says what is wrong with it.
    let name = hod_api::path_segment(name);
    if scope.org_wide {
        return Ok(format!("/orgs/{org}/secrets/{name}"));
    }
    let project = context::project(api, org, scope.project.as_deref())?
        .ok_or_else(|| anyhow::anyhow!("not in a git checkout: pass --project, or --org-wide"))?;
    let project = hod_api::path_segment(&project);
    Ok(format!("/orgs/{org}/projects/{project}/secrets/{name}"))
}

/// `app/NAME`, or `NAME (org-wide)`.
fn label(s: &Secret) -> String {
    match &s.project {
        Some(p) => format!("{p}/{}", s.name),
        None => format!("{} (org-wide)", s.name),
    }
}

/// `--with NAME=VALUE` pins, by input name.
fn parse_pins(with: &[String]) -> Result<BTreeMap<String, Vec<String>>> {
    let mut pins: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for w in with {
        let Some((name, value)) = w.split_once('=') else {
            anyhow::bail!("--with {w}: NAME=VALUE, such as registry=https://npm.acme.internal/");
        };
        let values = pins.entry(name.to_string()).or_default();
        if !values.iter().any(|v| v == value) {
            values.push(value.to_string());
        }
    }
    Ok(pins)
}

/// What a sealed secret is sealed to: its components, then its pins.
fn sealed_to(s: &Secret) -> String {
    if s.components.is_empty() {
        return "-".into();
    }
    let mut out = s.components.join(", ");
    for (input, values) in &s.pins {
        out.push_str(&format!("; {input}={}", values.join("|")));
    }
    out
}

fn show_list(secrets: &[Secret], project: Option<&str>, now: OffsetDateTime) -> String {
    if secrets.is_empty() {
        return "no secrets\n".into();
    }
    let rows: Vec<[String; 6]> = secrets
        .iter()
        .map(|s| {
            // An org-wide secret a project has its own of isn't what its
            // runs get.
            let shadowed = project.is_some()
                && s.project.is_none()
                && secrets
                    .iter()
                    .any(|o| o.project.is_some() && o.name == s.name);
            [
                s.name.clone(),
                match (&s.project, shadowed) {
                    (Some(p), _) => p.clone(),
                    (None, false) => "(org)".into(),
                    (None, true) => "(org, hidden by the project's)".into(),
                },
                if s.rule.is_empty() {
                    "-".into()
                } else {
                    s.rule.clone()
                },
                sealed_to(s),
                s.version.to_string(),
                format!("{} ago", duration(now - s.updated_at)),
            ]
        })
        .collect();
    table(
        ["SECRET", "SCOPE", "RULE", "SEALED TO", "VERSION", "UPDATED"],
        &rows,
    )
}

#[cfg(test)]
mod tests;
