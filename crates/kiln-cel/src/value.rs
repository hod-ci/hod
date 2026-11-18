//! Protobuf messages as CEL values.

use std::collections::HashMap;
use std::sync::Arc;

use cel::Value;
use cel::objects::{Key, Map};
use prost_reflect::{DescriptorPool, DynamicMessage, MapKey, ReflectMessage};

use crate::Error;

/// Converts protobuf messages to CEL values using Kiln's descriptors.
///
/// A message becomes a map from proto field names (`changed_files`, not the
/// JSON name) to values, as the checker sees it. A message field that isn't
/// set is left out, so `has(event.pull_request)` is false; reading it without
/// `has()` is an evaluation error. Scalar and repeated fields are always present.
pub struct Reflector {
    pool: DescriptorPool,
}

impl Reflector {
    /// A reflector for the message types in a serialized `FileDescriptorSet`.
    pub fn new(descriptor_set: &[u8]) -> Result<Self, Error> {
        let pool = DescriptorPool::decode(descriptor_set)
            .map_err(|e| Error::new(format!("descriptors: {e}")))?;
        Ok(Reflector { pool })
    }

    /// Converts the binary encoding of a message of type `full_name`
    /// (`kiln.v1.Event`) to a CEL value.
    pub fn message(&self, full_name: &str, encoded: &[u8]) -> Result<Value, Error> {
        let desc = self
            .pool
            .get_message_by_name(full_name)
            .ok_or_else(|| Error::new(format!("unknown message type {full_name}")))?;
        let msg = DynamicMessage::decode(desc, encoded)
            .map_err(|e| Error::new(format!("{full_name}: {e}")))?;
        Ok(message_value(&msg))
    }
}

fn message_value(msg: &DynamicMessage) -> Value {
    let mut fields = HashMap::new();
    for field in msg.descriptor().fields() {
        let singular_message =
            !field.is_list() && !field.is_map() && field.kind().as_message().is_some();
        if singular_message && !msg.has_field(&field) {
            continue;
        }
        let v = msg.get_field(&field);
        fields.insert(Key::from(field.name().to_string()), field_value(&v));
    }
    Value::Map(Map {
        map: Arc::new(fields),
    })
}

fn field_value(v: &prost_reflect::Value) -> Value {
    use prost_reflect::Value as V;
    match v {
        V::Bool(b) => Value::Bool(*b),
        V::I32(i) => Value::Int((*i).into()),
        V::I64(i) => Value::Int(*i),
        V::U32(u) => Value::UInt((*u).into()),
        V::U64(u) => Value::UInt(*u),
        V::F32(f) => Value::Float((*f).into()),
        V::F64(f) => Value::Float(*f),
        V::String(s) => Value::String(Arc::new(s.clone())),
        V::Bytes(b) => Value::Bytes(Arc::new(b.to_vec())),
        V::EnumNumber(n) => Value::Int((*n).into()),
        V::Message(m) => message_value(m),
        V::List(items) => Value::List(Arc::new(items.iter().map(field_value).collect())),
        V::Map(entries) => {
            let map = entries
                .iter()
                .map(|(k, v)| {
                    let key = match k {
                        MapKey::Bool(b) => Key::from(*b),
                        MapKey::I32(i) => Key::from(i64::from(*i)),
                        MapKey::I64(i) => Key::from(*i),
                        MapKey::U32(u) => Key::Uint((*u).into()),
                        MapKey::U64(u) => Key::Uint(*u),
                        MapKey::String(s) => Key::from(s.clone()),
                    };
                    (key, field_value(v))
                })
                .collect();
            Value::Map(Map { map: Arc::new(map) })
        }
    }
}

/// Converts a value to text for a `${{ }}` template, as CEL's `string()`
/// does. `None` for lists, maps and other values without a text form.
pub fn to_text(v: &Value) -> Option<String> {
    Some(match v {
        Value::String(s) => s.to_string(),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Float(f) => format_double(*f),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    })
}

/// Formats a value for people: strings quoted, lists and maps in CEL syntax.
pub fn display(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{:?}", s.as_str()),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => format!("{u}u"),
        Value::Float(f) => format_double(*f),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Bytes(b) => format!("b{:?}", String::from_utf8_lossy(b)),
        Value::List(items) => format!(
            "[{}]",
            items.iter().map(display).collect::<Vec<_>>().join(", ")
        ),
        Value::Map(m) => {
            let mut entries: Vec<String> = m
                .map
                .iter()
                .map(|(k, v)| format!("{}: {}", display(&Value::from(k.clone())), display(v)))
                .collect();
            entries.sort();
            format!("{{{}}}", entries.join(", "))
        }
        other => format!("{other:?}"),
    }
}

/// CEL's `string(double)`: no trailing `.0` for whole numbers, as in cel-go.
fn format_double(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e21 {
        format!("{f:.0}")
    } else {
        f.to_string()
    }
}
