//! `matrix:` and `runs-on`: a job's instances, and where each runs.

use std::collections::HashMap;
use std::sync::Arc;

use kiln_cel::objects_compat::{Key, Map};
use kiln_cel::{Activation, Evaluator, Outcome, Value};
use kiln_proto::kiln::v1 as ir;

use super::names::is_ident;
use super::{Compiler, MAX_MATRIX_JOBS, Matrix, MatrixKeys, Scope, loc};
use crate::diag::Pos;
use crate::yaml;
use crate::yaml::{Kind, Node};

/// A matrix instance's name: `test (linux, 1.22)`.
pub(super) fn instance_name(job: &str, values: &[(String, String)]) -> String {
    let values: Vec<&str> = values.iter().map(|(_, v)| v.as_str()).collect();
    format!("{job} ({})", values.join(", "))
}

pub(super) fn instance_index(j: &ir::Job) -> u32 {
    j.matrix.as_option().map_or(0, |m| m.index)
}

pub(super) fn null_at(pos: Pos) -> Node {
    Node {
        kind: Kind::Scalar(yaml::Scalar {
            value: String::new(),
            style: yaml_rust2::scanner::TScalarStyle::Plain,
            verbatim_at: None,
        }),
        pos,
    }
}

impl Compiler<'_> {
    /// A job's `matrix:`: a list of mappings from keys to values, each
    /// expanded into every combination of its values, or one such mapping.
    pub(super) fn matrix(&mut self, n: &Node, job: &str) -> Matrix {
        let what = format!("job {job}: matrix");
        let maps: Vec<&Node> = match &n.kind {
            Kind::Map(_) => vec![n],
            Kind::Seq(items) if !items.is_empty() => items.iter().collect(),
            Kind::Alias => {
                self.diags
                    .add(n.pos, format!("{what}: YAML aliases are not supported"));
                return Matrix::default();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what} must be a list of mappings from keys to values, or one mapping"
                    ),
                );
                return Matrix::default();
            }
        };
        let single = matches!(n.kind, Kind::Map(_));
        let mut ok = true;
        let mut m = Matrix::default();
        let mut products: Vec<Vec<(String, Vec<String>)>> = Vec::new();
        for (i, node) in maps.iter().enumerate() {
            let ewhat = if single {
                what.clone()
            } else {
                format!("{what}: entry {}", i + 1)
            };
            let mut dims = Vec::new();
            if !matches!(node.kind, Kind::Map(_)) {
                self.diags.add(
                    node.pos,
                    format!("{ewhat} must be a mapping from keys to values"),
                );
                ok = false;
            } else {
                let entries = self.mapping(node, &ewhat);
                if entries.is_empty() {
                    self.diags
                        .add(node.pos, format!("{ewhat} needs at least one key"));
                    ok = false;
                }
                for e in entries {
                    if !is_ident(&e.key) {
                        self.diags.add(
                            e.key_pos,
                            format!(
                                "{ewhat}: {:?} is not a valid key (letters, digits and _)",
                                e.key
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    let vwhat = format!("{ewhat}: {}", e.key);
                    let errors = self.diags.items.len();
                    let values = self.string_list(&e.value, &vwhat);
                    if self.diags.items.len() > errors {
                        ok = false;
                    } else if values.is_empty() {
                        self.diags
                            .add(e.value.pos, format!("{vwhat} needs at least one value"));
                        ok = false;
                    } else if values
                        .iter()
                        .any(|v| v.trim().is_empty() || v.chars().any(char::is_control))
                    {
                        self.diags.add(
                            e.value.pos,
                            format!(
                                "{vwhat}: values must not be empty or contain control characters"
                            ),
                        );
                        ok = false;
                    }
                    dims.push((e.key, values));
                }
            }
            let names: Vec<String> = dims.iter().map(|(k, _)| k.clone()).collect();
            for k in &names {
                if !m.keys.all.contains(k) {
                    m.keys.all.push(k.clone());
                }
            }
            m.keys.entries.push(names);
            products.push(dims);
        }
        if !ok {
            return m;
        }
        let total = products.iter().try_fold(0usize, |t, dims| {
            dims.iter()
                .try_fold(1usize, |p, (_, v)| p.checked_mul(v.len()))
                .and_then(|p| t.checked_add(p))
        });
        match total {
            Some(t) if t <= MAX_MATRIX_JOBS => {}
            Some(t) => {
                self.diags.add(
                    n.pos,
                    format!("{what} makes {t} jobs; at most {MAX_MATRIX_JOBS} are allowed"),
                );
                return m;
            }
            None => {
                self.diags.add(
                    n.pos,
                    format!("{what} makes more than {MAX_MATRIX_JOBS} jobs"),
                );
                return m;
            }
        }
        // Every combination, the first key outermost, as GitHub orders them.
        let mut instances: Vec<Vec<(String, String)>> = Vec::new();
        for dims in &products {
            let mut combos: Vec<Vec<(String, String)>> = vec![Vec::new()];
            for (k, values) in dims {
                combos = combos
                    .into_iter()
                    .flat_map(|c| {
                        values.iter().map(move |v| {
                            let mut c = c.clone();
                            c.push((k.clone(), v.clone()));
                            c
                        })
                    })
                    .collect();
            }
            instances.extend(combos);
        }
        let mut sets: Vec<Vec<(String, String)>> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for (i, values) in instances.iter().enumerate() {
            let mut set = values.clone();
            set.sort();
            let name = instance_name(job, values);
            if let Some(first) = sets.iter().position(|s| *s == set) {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: {name:?} is listed twice (combinations {} and {})",
                        first + 1,
                        i + 1
                    ),
                );
                ok = false;
            } else if let Some(first) = names.iter().position(|s| *s == name) {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: combinations {} and {} would both be named {name:?}",
                        first + 1,
                        i + 1
                    ),
                );
                ok = false;
            }
            sets.push(set);
            names.push(name);
        }
        if ok {
            m.instances = instances;
        }
        m
    }

    /// A job's `runs-on` labels, as templates. Only a matrix job's labels may
    /// contain `${{ }}`, reading `matrix.*`: labels are fixed when the
    /// pipeline compiles, since the server matches them to runners.
    pub(super) fn runs_on(
        &mut self,
        n: &Node,
        what: &str,
        keys: Option<&MatrixKeys>,
    ) -> Vec<ir::Template> {
        let what = format!("{what}: runs-on");
        let items: Vec<Node> = match &n.kind {
            _ if n.is_null() => Vec::new(),
            Kind::Seq(items) => items.clone(),
            _ => vec![n.clone()],
        };
        let mut out = Vec::new();
        for item in &items {
            let Some(text) = self.scalar(item, &format!("{what} item")) else {
                continue;
            };
            if !text.contains("${{") {
                out.push(ir::Template {
                    parts: vec![ir::TemplatePart {
                        part: Some(ir::__buffa::oneof::template_part::Part::Literal(text)),
                        ..Default::default()
                    }],
                    location: loc(item.pos),
                    ..Default::default()
                });
                continue;
            }
            match keys {
                None => self.diags.add(
                    item.pos,
                    format!("{what}: ${{{{ }}}} is only allowed in a job with a matrix, as ${{{{ matrix.<key> }}}}"),
                ),
                Some(keys) => {
                    if let Some(t) = self.template(item, what.clone(), Scope::RunsOn(keys)) {
                        out.push(t);
                    }
                }
            }
        }
        out
    }

    /// Renders `runs-on` labels for one matrix instance (no values for a
    /// plain job).
    pub(super) fn resolve_runs_on(
        &mut self,
        labels: &[ir::Template],
        values: &[(String, String)],
        what: &str,
    ) -> Vec<String> {
        use ir::__buffa::oneof::template_part::Part;
        let matrix: HashMap<Key, Value> = values
            .iter()
            .map(|(k, v)| (Key::from(k.clone()), Value::from(v.clone())))
            .collect();
        let act = Activation::new().set(
            "matrix",
            Value::Map(Map {
                map: Arc::new(matrix),
            }),
        );
        let evaluator = self.evaluator.get_or_insert_with(Evaluator::new);
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for t in labels {
            let mut label = String::new();
            for part in &t.parts {
                match &part.part {
                    Some(Part::Literal(s)) => label.push_str(s),
                    Some(Part::Expr(x)) => match evaluator.eval(&x.source, &act) {
                        Ok(Outcome::Value(v)) => match kiln_cel::to_text(&v) {
                            Some(s) => label.push_str(&s),
                            None => problems.push(format!(
                                "{what}: runs-on: {:?} is {}, not text",
                                x.source,
                                kiln_cel::display(&v)
                            )),
                        },
                        Ok(Outcome::Unknown) => {}
                        Err(e) => {
                            problems.push(format!("{what}: runs-on: {:?}: {}", x.source, e.0))
                        }
                    },
                    None => {}
                }
            }
            if label.trim().is_empty() {
                problems.push(format!("{what}: runs-on: a label is empty"));
            }
            out.push(label);
        }
        let pos = labels
            .first()
            .and_then(|t| t.location.as_option())
            .map(|l| Pos {
                line: l.line,
                column: l.column,
            })
            .unwrap_or_default();
        for p in problems {
            self.diags.add(pos, p);
        }
        out
    }
}
