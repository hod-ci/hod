//! Step outputs: typed values a step writes to `$HOD_OUTPUTS/<name>` and
//! the jobs that need its job read as `jobs.<job>.outputs.<name>`
//! (design/pipeline-format.md, Outputs).

use std::collections::HashMap;
use std::sync::Arc;

use hod_cel::Value;
use hod_cel::objects_compat::{Key, Map};
use hod_proto::hod::v1 as ir;

use ir::output_value::Kind;

/// Most bytes one output may take, as written.
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// Most bytes a job's outputs may take together, as written.
pub const MAX_JOB_OUTPUT_BYTES: usize = 64 * 1024;

/// Reads an output of type `ty` from what a step wrote to its file:
/// - `string`: the text, without trailing newlines (so `echo` works);
/// - `bool`: `true` or `false`;
/// - `int`: a decimal integer that fits in 64 bits;
/// - `list(string)`: a JSON array of strings.
///
/// Surrounding whitespace is ignored for all but `string`. The error says
/// what was expected, for the step's failure.
pub fn parse(ty: &str, raw: &[u8]) -> Result<ir::OutputValue, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "it isn't UTF-8 text".to_string())?;
    let kind =
        match ty {
            "string" => Kind::String(text.trim_end_matches(['\n', '\r']).to_string()),
            "bool" => match text.trim() {
                "true" => Kind::Bool(true),
                "false" => Kind::Bool(false),
                other => return Err(format!("a bool is true or false, not {}", quote(other))),
            },
            "int" => {
                let t = text.trim();
                Kind::Int(t.parse().map_err(|_| {
                    format!("an int is a whole number such as 42, not {}", quote(t))
                })?)
            }
            "list(string)" => {
                let items: Vec<String> = serde_json::from_str(text.trim()).map_err(|_| {
                    format!(
                        "a list(string) is a JSON array of strings such as [\"a\",\"b\"], not {}",
                        quote(text.trim())
                    )
                })?;
                Kind::List(Box::new(ir::StringList {
                    items,
                    ..Default::default()
                }))
            }
            other => return Err(format!("unknown output type {other:?}")),
        };
    Ok(ir::OutputValue {
        kind: Some(kind),
        ..Default::default()
    })
}

/// A short, quoted excerpt of what was written, for messages.
fn quote(s: &str) -> String {
    let mut short: String = s.chars().take(40).collect();
    if short.len() < s.len() {
        short.push('…');
    }
    format!("{short:?}")
}

/// The CEL type of a value, as `outputs:` declares it.
pub fn type_of(v: &ir::OutputValue) -> &'static str {
    match &v.kind {
        Some(Kind::String(_)) | None => "string",
        Some(Kind::Bool(_)) => "bool",
        Some(Kind::Int(_)) => "int",
        Some(Kind::List(_)) => "list(string)",
    }
}

/// The value as JSON: `"1.2.0"`, `true`, `42`, `["a","b"]`.
pub fn to_json(v: &ir::OutputValue) -> serde_json::Value {
    match &v.kind {
        Some(Kind::String(s)) => s.clone().into(),
        Some(Kind::Bool(b)) => (*b).into(),
        Some(Kind::Int(i)) => (*i).into(),
        Some(Kind::List(l)) => l.items.clone().into(),
        None => serde_json::Value::Null,
    }
}

/// A value from its JSON form ([`to_json`]); `None` for anything else.
pub fn from_json(j: &serde_json::Value) -> Option<ir::OutputValue> {
    let kind = match j {
        serde_json::Value::String(s) => Kind::String(s.clone()),
        serde_json::Value::Bool(b) => Kind::Bool(*b),
        serde_json::Value::Number(n) => Kind::Int(n.as_i64()?),
        serde_json::Value::Array(items) => Kind::List(Box::new(ir::StringList {
            items: items
                .iter()
                .map(|i| i.as_str().map(str::to_string))
                .collect::<Option<_>>()?,
            ..Default::default()
        })),
        _ => return None,
    };
    Some(ir::OutputValue {
        kind: Some(kind),
        ..Default::default()
    })
}

/// How many bytes the value takes, as a step would write it: a string's
/// text, a list's JSON. What [`MAX_OUTPUT_BYTES`] limits.
pub fn size(v: &ir::OutputValue) -> usize {
    match &v.kind {
        Some(Kind::String(s)) => s.len(),
        _ => to_json(v).to_string().len(),
    }
}

/// The value for CEL.
pub fn to_cel(v: &ir::OutputValue) -> Value {
    match &v.kind {
        Some(Kind::String(s)) => Value::from(s.clone()),
        Some(Kind::Bool(b)) => Value::Bool(*b),
        Some(Kind::Int(i)) => Value::Int(*i),
        Some(Kind::List(l)) => Value::List(Arc::new(
            l.items.iter().map(|s| Value::from(s.clone())).collect(),
        )),
        None => Value::Null,
    }
}

/// A job's outputs as a CEL map, by name.
pub(crate) fn to_cel_map<'a>(
    outputs: impl IntoIterator<Item = (&'a String, &'a ir::OutputValue)>,
) -> Value {
    let map = outputs
        .into_iter()
        .map(|(k, v)| (Key::from(k.clone()), to_cel(v)))
        .collect();
    map_value(map)
}

/// A step's or a job's value in CEL, `steps.<id>` and `jobs.<name>`:
/// `{result, outputs}`.
pub(crate) fn result_value<'a>(
    result: &str,
    outputs: impl IntoIterator<Item = (&'a String, &'a ir::OutputValue)>,
) -> Value {
    map_value(HashMap::from([
        (Key::from("result"), Value::from(result.to_string())),
        (Key::from("outputs"), to_cel_map(outputs)),
    ]))
}

/// A CEL map value.
pub(crate) fn map_value(map: HashMap<Key, Value>) -> Value {
    Value::Map(Map { map: Arc::new(map) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(ty: &str, raw: &str) -> Result<Kind, String> {
        parse(ty, raw.as_bytes()).map(|v| v.kind.unwrap())
    }

    #[test]
    fn parses_each_type() {
        assert_eq!(kind("string", "1.2.0\n"), Ok(Kind::String("1.2.0".into())));
        assert_eq!(
            kind("string", "a\n\nb\r\n\n"),
            Ok(Kind::String("a\n\nb".into())),
            "inner newlines stay"
        );
        assert_eq!(kind("string", "  x "), Ok(Kind::String("  x ".into())));
        assert_eq!(kind("bool", " true\n"), Ok(Kind::Bool(true)));
        assert_eq!(kind("int", "-42\n"), Ok(Kind::Int(-42)));
        assert_eq!(
            kind("list(string)", "[\"a\", \"b\"]\n"),
            Ok(Kind::List(Box::new(ir::StringList {
                items: vec!["a".into(), "b".into()],
                ..Default::default()
            })))
        );
    }

    #[test]
    fn says_what_was_expected() {
        assert_eq!(
            kind("bool", "yes"),
            Err("a bool is true or false, not \"yes\"".into())
        );
        assert!(
            kind("int", "1.5")
                .unwrap_err()
                .starts_with("an int is a whole number")
        );
        assert!(kind("int", "99999999999999999999").is_err());
        assert!(
            kind("list(string)", "a\nb")
                .unwrap_err()
                .starts_with("a list(string) is a JSON array of strings")
        );
        assert!(kind("list(string)", "[1]").is_err());
        assert_eq!(parse("string", &[0xff]).unwrap_err(), "it isn't UTF-8 text");
    }

    #[test]
    fn json_round_trips() {
        for (ty, raw) in [
            ("string", "x"),
            ("bool", "false"),
            ("int", "7"),
            ("list(string)", "[\"a\"]"),
        ] {
            let v = parse(ty, raw.as_bytes()).unwrap();
            assert_eq!(from_json(&to_json(&v)), Some(v.clone()));
            assert_eq!(type_of(&v), ty);
        }
        assert_eq!(from_json(&serde_json::json!(1.5)), None);
        assert_eq!(from_json(&serde_json::json!({"a": 1})), None);
    }
}
