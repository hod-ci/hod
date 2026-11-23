//! `-o, --output`: a table for people, or the REST API's own types as JSON
//! or YAML for scripts and agents (docs/design/cli.md, section 3). The JSON
//! and YAML fields are kiln-api's, so they're versioned with the API.

use clap::{Args, ValueEnum};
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
        crate::client::print_out(&text)?;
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
