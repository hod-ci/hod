//! How `hod --help` looks, and the reference docs made from the command
//! tree (design/cli.md, phase A): commands grouped into sections, help
//! styled with Hod's Ember accent, man pages (clap_mangen) and a Markdown
//! reference (docs/content/reference/cli.md, `just cli-docs`).

use anyhow::Context as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::builder::styling::{Color, RgbColor, Style, Styles};
use clap::{Args, Command};

use crate::Result;

/// Hod's accent (design/ui.md).
const EMBER: Color = Color::Rgb(RgbColor(0xFF, 0x7A, 0x45));

/// The root help's sections, and the commands in each. clap has no
/// subcommand groups, so the root help is laid out by hand from this.
pub(crate) const SECTIONS: &[(&str, &[&str])] = &[
    (
        "Pipelines, on this machine",
        &["validate", "plan", "schema", "local", "component"],
    ),
    (
        "Runs on a server",
        &[
            "login", "logout", "token", "ui", "run", "view", "watch", "logs", "project",
            "schedule", "secret",
        ],
    ),
    ("Server admin", &["runner", "github", "webhook"]),
    ("Other", &["completion", "version", "help"]),
];

/// Help styles: headers and usage in the accent, commands and flags bold.
fn styles() -> Styles {
    let accent = Style::new().bold().fg_color(Some(EMBER));
    Styles::styled()
        .header(accent)
        .usage(accent)
        .literal(Style::new().bold())
        .placeholder(Style::new())
}

/// The CLI's command, as parsed and documented: styled, with the root help
/// in sections, and without environment variables' values in help (they
/// can be private, and docs must not depend on who builds them).
pub(crate) fn command(cmd: Command) -> Command {
    let cmd = hide_env_values(short_forms(cmd).styles(styles()));
    let template = root_template(&cmd);
    cmd.help_template(template)
}

/// The short forms of the run group's most used commands: `hod logs`,
/// `watch` and `view` take `hod run …`'s about and examples, so the two
/// can't drift apart.
fn short_forms(cmd: Command) -> Command {
    let forms: Vec<_> = ["logs", "watch", "view"]
        .into_iter()
        .map(|name| {
            let full = cmd
                .find_subcommand("run")
                .and_then(|g| g.find_subcommand(name))
                .unwrap_or_else(|| panic!("no hod run {name}"));
            let about = format!(
                "{} (hod run {name})",
                full.get_about()
                    .map(ToString::to_string)
                    .unwrap_or_default()
            );
            (name, about, full.get_after_help().cloned())
        })
        .collect();
    // `mut_subcommands` keeps the order; `mut_subcommand` would move each
    // to the end, after `version` in the reference and man pages.
    cmd.mut_subcommands(|c| {
        let Some((_, about, after)) = forms.iter().find(|(n, _, _)| c.get_name() == *n) else {
            return c;
        };
        let c = c.about(about.clone());
        match after {
            Some(a) => c.after_help(a.clone()),
            None => c,
        }
    })
}

fn hide_env_values(cmd: Command) -> Command {
    cmd.mut_args(|a| a.hide_env_values(true))
        .mut_subcommands(hide_env_values)
}

/// The root help: about, usage, the command sections, then the options.
fn root_template(cmd: &Command) -> String {
    let header = Style::new().bold().fg_color(Some(EMBER));
    let literal = Style::new().bold();
    let width = SECTIONS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|n| n.len())
        .max()
        .unwrap_or(0);
    let mut out = String::from("{about-with-newline}\n{usage-heading} {usage}\n");
    for (title, names) in SECTIONS {
        out.push_str(&format!("\n{header}{title}:{header:#}\n"));
        for name in *names {
            let about = if *name == "help" {
                "Print this message or the help of the given command".to_string()
            } else {
                cmd.find_subcommand(name)
                    .and_then(|c| c.get_about())
                    .map(|a| a.to_string())
                    .unwrap_or_default()
            };
            out.push_str(&format!("  {literal}{name:width$}{literal:#}  {about}\n"));
        }
    }
    // The options, rendered by clap from a command with only the root's
    // arguments: `{all-args}` would list the commands again, ungrouped.
    let args = Command::new("hod")
        .version(crate::VERSION)
        .styles(styles())
        .args(cmd.get_arguments().cloned())
        .help_template("{all-args}")
        .render_help();
    out.push('\n');
    out.push_str(&args.ansi().to_string());
    out.push_str("\n{after-help}");
    out
}

/// `hod __docs`.
#[derive(Args)]
pub(crate) struct DocsArgs {
    /// Write the Markdown reference here
    #[arg(long, value_name = "FILE")]
    markdown: Option<PathBuf>,
    /// Write man pages into this directory
    #[arg(long, value_name = "DIR")]
    man: Option<PathBuf>,
}

/// Writes the reference docs.
pub(crate) fn docs(args: DocsArgs, cmd: Command) -> Result<ExitCode> {
    if let Some(path) = &args.markdown {
        std::fs::write(path, markdown(cmd.clone())).with_context(|| path.display().to_string())?;
    }
    if let Some(dir) = &args.man {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        clap_mangen::generate_to(cmd, dir).with_context(|| dir.display().to_string())?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The command reference: the root help, then one section per group of
/// [`SECTIONS`], with each command's help (and its subcommands', in tree
/// order) under a heading of its own.
pub(crate) fn markdown(mut cmd: Command) -> String {
    cmd.build();
    let mut out = String::from(
        "---\ntitle: hod command reference\ndescription: \"Every hod command and its options, as hod <command> --help prints them.\"\n---\n\n# hod command reference\n\nThe same text as `hod <command> --help`. `just cli-docs` generates this page from the command tree: don't edit it by hand.\n",
    );
    out.push_str(&format!("\n## hod\n\n{}", help_block(&cmd)));
    for (title, names) in SECTIONS {
        let subs: Vec<&Command> = names
            .iter()
            .filter(|name| **name != "help")
            .filter_map(|name| cmd.find_subcommand(name))
            .filter(|sub| !sub.is_hide_set())
            .collect();
        if subs.is_empty() {
            continue;
        }
        out.push_str(&format!("\n## {title}\n"));
        for sub in subs {
            section(sub, &format!("hod {}", sub.get_name()), &mut out);
        }
    }
    out
}

fn section(cmd: &Command, path: &str, out: &mut String) {
    out.push_str(&format!("\n### {path}\n\n{}", help_block(cmd)));
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        if sub.get_name() == "help" {
            continue;
        }
        section(sub, &format!("{path} {}", sub.get_name()), out);
    }
}

/// A command's long help, as a text block.
fn help_block(cmd: &Command) -> String {
    let help = cmd.clone().render_long_help().to_string();
    let help: Vec<&str> = help.lines().map(str::trim_end).collect();
    format!("```text\n{}\n```\n", help.join("\n").trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_in_a_section() {
        let cmd = crate::cli_command();
        let listed: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|(_, n)| n.iter().copied())
            .collect();
        for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
            assert!(
                listed.contains(&sub.get_name()),
                "{} isn't in a help section",
                sub.get_name()
            );
        }
        for name in listed.iter().filter(|n| **n != "help") {
            assert!(cmd.find_subcommand(name).is_some(), "no command {name}");
        }
        crate::cli_command().debug_assert();
    }

    #[test]
    fn short_forms_match_the_run_group() {
        let cmd = crate::cli_command();
        let runs = cmd.find_subcommand("run").unwrap();
        for name in ["logs", "watch", "view"] {
            let short = cmd.find_subcommand(name).unwrap();
            let full = runs.find_subcommand(name).unwrap();
            let about = short.get_about().unwrap().to_string();
            assert!(
                about.starts_with(&full.get_about().unwrap().to_string()),
                "{about}"
            );
            assert_eq!(
                short.get_after_help().map(ToString::to_string),
                full.get_after_help().map(ToString::to_string)
            );
        }
    }

    #[test]
    fn help_shows_one_default_per_flag() {
        let mut cmd = crate::cli_command();
        cmd.build();
        let trigger = cmd
            .find_subcommand("run")
            .and_then(|r| r.find_subcommand("trigger"))
            .unwrap();
        let help = trigger.clone().render_help().to_string();
        let line = help.lines().find(|l| l.contains("--ref")).unwrap();
        assert_eq!(line.matches("[default").count(), 1, "{line}");
    }

    #[test]
    fn committed_reference_is_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/content/reference/cli.md"
        );
        let committed = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            committed == markdown(crate::cli_command()),
            "docs/content/reference/cli.md is out of date: run just cli-docs"
        );
    }
}
