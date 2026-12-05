//! `-o, --output`: a table for people, or the REST API's own types as JSON
//! or YAML for scripts and agents (design/cli.md, section 3). The JSON
//! and YAML fields are hod-api's, so they're versioned with the API.

use std::io::Write;
use std::process::ExitCode;

use clap::{Args, ValueEnum};
use hod_api::{Job, JobStatus, Run, RunResult, RunStatus};
use serde::Serialize;
use yaml_rust2::{Yaml, YamlEmitter};

use crate::Result;

/// The output format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    /// Columns for people
    #[default]
    Table,
    /// The API's JSON
    Json,
    /// The API's fields as YAML
    Yaml,
}

/// The `-o` flag.
#[derive(Args, Clone, Copy, Debug, Default)]
pub(crate) struct OutputArg {
    /// Output format
    #[arg(short, long = "output", value_enum, default_value_t = Format::Table)]
    pub(crate) output: Format,
}

impl OutputArg {
    /// Prints `value` in the chosen format; `table` renders it for people.
    pub(crate) fn print<T: Serialize>(
        self,
        value: &T,
        table: impl FnOnce() -> String,
    ) -> Result<()> {
        let text = match self.output {
            Format::Table => table(),
            Format::Json => {
                let mut s = serde_json::to_string_pretty(value)?;
                s.push('\n');
                s
            }
            Format::Yaml => yaml(&serde_json::to_value(value)?),
        };
        crate::output::print_out(&text)?;
        Ok(())
    }

    /// Whether the output is for people.
    pub(crate) fn is_table(self) -> bool {
        self.output == Format::Table
    }
}

/// A JSON value as a YAML document. Keys come out sorted, as in kubectl's
/// YAML.
pub(crate) fn yaml(v: &serde_json::Value) -> String {
    let mut out = String::new();
    YamlEmitter::new(&mut out)
        .dump(&to_yaml(v))
        .expect("emitting to a String doesn't fail");
    let mut out = out
        .strip_prefix("---\n")
        .or_else(|| out.strip_prefix("--- "))
        .unwrap_or(&out)
        .to_string();
    out.push('\n');
    out
}

fn to_yaml(v: &serde_json::Value) -> Yaml {
    use serde_json::Value;
    match v {
        Value::Null => Yaml::Null,
        Value::Bool(b) => Yaml::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Yaml::Integer(i),
            None => Yaml::Real(n.to_string()),
        },
        Value::String(s) => Yaml::String(s.clone()),
        Value::Array(a) => Yaml::Array(a.iter().map(to_yaml).collect()),
        Value::Object(o) => Yaml::Hash(
            o.iter()
                .map(|(k, v)| (Yaml::String(k.clone()), to_yaml(v)))
                .collect(),
        ),
    }
}

/// Writes to stdout in one call, so lines from jobs' streams don't mix.
pub(crate) fn print_out(s: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(s.as_bytes())?;
    out.flush()
}

/// Where a run is, or how it ended once it has.
pub(crate) fn run_state(r: &Run) -> String {
    match (r.status, r.result) {
        (RunStatus::Ended, Some(result)) => result.to_string(),
        (status, _) => status.to_string(),
    }
}

/// Where a job is, or how it ended once it has.
pub(crate) fn job_state(j: &Job) -> String {
    match (j.status, j.result) {
        (JobStatus::Ended, Some(result)) if j.allowed => format!("{result} (allowed)"),
        (JobStatus::Ended, Some(result)) => result.to_string(),
        (status, _) => status.to_string(),
    }
}

/// Why a job is where it is: its reason, and its reason code if it has one.
pub(crate) fn job_why(j: &Job) -> String {
    match j.reason_code {
        Some(code) => format!("{} ({code})", j.reason),
        None => j.reason.clone(),
    }
}

/// The exit code for a run that ended: success only if the run did.
pub(crate) fn run_exit(r: &Run) -> ExitCode {
    if r.result == Some(RunResult::Success) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Rows under a header, in columns padded to their widest cell.
pub(crate) fn table<const N: usize>(head: [&str; N], rows: &[[String; N]]) -> String {
    let mut widths = head.map(str::len);
    for row in rows {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: &[&str]| {
        let mut s = String::new();
        for (i, (c, w)) in cells.iter().zip(widths).enumerate() {
            if i + 1 == cells.len() {
                s.push_str(c);
            } else {
                let pad = w.saturating_sub(c.chars().count());
                s.push_str(c);
                s.push_str(&" ".repeat(pad + 2));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    let mut out = line(&head);
    for row in rows {
        out.push_str(&line(&row.each_ref().map(String::as_str)));
    }
    out
}

/// A duration, short: 42s, 3m12s, 2h05m, 4d.
pub(crate) fn duration(d: time::Duration) -> String {
    let s = d.whole_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        3600..86400 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_keeps_types_and_quotes_what_needs_it() {
        let v = serde_json::json!({
            "number": 12,
            "ratio": 0.5,
            "result": null,
            "ok": true,
            "ref": "refs/heads/main",
            "sha": "0123",
            "looks_like_bool": "true",
            "jobs": [{"name": "test", "needs": []}],
        });
        let text = yaml(&v);
        assert_eq!(
            text,
            r#"jobs:
  - name: test
    needs: []
looks_like_bool: "true"
number: 12
ok: true
ratio: 0.5
ref: refs/heads/main
result: ~
sha: "0123"
"#
        );
        let back = yaml_rust2::YamlLoader::load_from_str(&text).unwrap();
        assert_eq!(back[0]["sha"].as_str(), Some("0123"));
        assert_eq!(back[0]["looks_like_bool"].as_str(), Some("true"));
    }
}
