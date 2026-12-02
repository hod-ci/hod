//! Which `vars.*`, `jobs.*`, `steps.*` and `matrix.*` an expression reads, and the patterns its
//! `changed()` calls take, from cel-rust's AST.

use cel::common::ast::{EntryExpr, Expr, IdedExpr, LiteralValue};

/// Names read as `vars.<name>`, `jobs.<name>` (or `jobs["<name>"]`) and
/// `matrix.<key>`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct References {
    /// `vars.<name>` references, in order of appearance, without duplicates.
    pub vars: Vec<String>,
    /// `jobs.<name>` references, in order of appearance, without duplicates.
    pub jobs: Vec<String>,
    /// `matrix.<key>` references, in order of appearance, without duplicates.
    pub matrix: Vec<String>,
    /// `jobs.<job>.outputs.<name>` references as `(job, name)`, in order of
    /// appearance, without duplicates. Their jobs are in `jobs` too.
    pub outputs: Vec<(String, String)>,
    /// The jobs in `jobs` read other than through their outputs: their
    /// `result`, or the whole job. Reading these is how an `if:` reacts to
    /// a failed need.
    pub results: Vec<String>,
    /// The arguments of `changed()` calls, in order: the text of string
    /// literals, `None` for anything else.
    pub patterns: Vec<Option<String>>,
    /// `steps.<id>` references (earlier steps of the same job), in order of
    /// appearance, without duplicates.
    pub steps: Vec<String>,
    /// `steps.<id>.outputs.<name>` references as `(id, name)`. Their ids
    /// are in `steps` too.
    pub step_outputs: Vec<(String, String)>,
    /// `inputs.<name>` references (a template's inputs), in order of
    /// appearance, without duplicates.
    pub inputs: Vec<String>,
}

/// The references in `source`, or `None` if it doesn't parse (the checker
/// reports the syntax error). Comprehension variables named `vars`, `jobs` or
/// `matrix` shadow the globals.
pub fn references(source: &str) -> Option<References> {
    let env = cel::Env::stdlib();
    let ast = env.parser().parse(source).ok()?;
    let mut refs = References::default();
    walk(&ast, &mut Vec::new(), &mut refs);
    Some(refs)
}

fn add(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|n| n == name) {
        list.push(name.to_string());
    }
}

fn global<'a>(e: &'a IdedExpr, scope: &[String]) -> Option<&'a str> {
    match &e.expr {
        Expr::Ident(name)
            if matches!(
                name.as_str(),
                "vars" | "jobs" | "matrix" | "steps" | "inputs"
            ) && !scope.iter().any(|s| s == name) =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// The job or step `e` names, under the global `root` (`jobs` or
/// `steps`): `<root>.<name>` or `<root>["<name>"]`.
fn named_ref<'a>(e: &'a IdedExpr, scope: &[String], root: &str) -> Option<&'a str> {
    match &e.expr {
        Expr::Select(s) if global(&s.operand, scope) == Some(root) => Some(&s.field),
        Expr::Call(c) => index_of(c, scope, |x, scope| {
            (global(x, scope) == Some(root)).then_some(())
        })
        .map(|(_, name)| name),
        _ => None,
    }
}

/// The job or step whose outputs `e` is: `<ref>.outputs` or
/// `<ref>["outputs"]`.
fn outputs_ref<'a>(e: &'a IdedExpr, scope: &[String], root: &str) -> Option<&'a str> {
    match &e.expr {
        Expr::Select(s) if s.field == "outputs" => named_ref(&s.operand, scope, root),
        Expr::Call(c) => index_of(c, scope, |x, scope| named_ref(x, scope, root))
            .filter(|(_, key)| *key == "outputs")
            .map(|(name, _)| name),
        _ => None,
    }
}

/// For `x["<literal>"]` where `of` accepts `x`: what it returned, and the literal.
fn index_of<'a, T>(
    c: &'a cel::common::ast::CallExpr,
    scope: &[String],
    of: impl Fn(&'a IdedExpr, &[String]) -> Option<T>,
) -> Option<(T, &'a str)> {
    if c.func_name != "_[_]" || c.args.len() != 2 {
        return None;
    }
    let Expr::Literal(LiteralValue::String(key)) = &c.args[1].expr else {
        return None;
    };
    Some((of(&c.args[0], scope)?, key.inner()))
}

fn add_output(refs: &mut References, root: &str, of: &str, name: &str) {
    let (names, outputs) = if root == "jobs" {
        (&mut refs.jobs, &mut refs.outputs)
    } else {
        (&mut refs.steps, &mut refs.step_outputs)
    };
    add(names, of);
    if !outputs.iter().any(|(j, n)| j == of && n == name) {
        outputs.push((of.to_string(), name.to_string()));
    }
}

fn walk(e: &IdedExpr, scope: &mut Vec<String>, refs: &mut References) {
    for root in ["jobs", "steps"] {
        if let Expr::Select(s) = &e.expr
            && let Some(of) = outputs_ref(&s.operand, scope, root)
        {
            add_output(refs, root, of, &s.field);
            return;
        }
        if let Expr::Call(c) = &e.expr
            && let Some((of, name)) = index_of(c, scope, |x, scope| outputs_ref(x, scope, root))
        {
            add_output(refs, root, of, name);
            return;
        }
    }
    match &e.expr {
        Expr::Select(s) => match global(&s.operand, scope) {
            Some("vars") => add(&mut refs.vars, &s.field),
            Some("matrix") => add(&mut refs.matrix, &s.field),
            Some("steps") => add(&mut refs.steps, &s.field),
            Some("inputs") => add(&mut refs.inputs, &s.field),
            Some(_) => {
                add(&mut refs.jobs, &s.field);
                add(&mut refs.results, &s.field);
            }
            None => walk(&s.operand, scope, refs),
        },
        Expr::Call(c) => {
            if c.func_name == "_[_]"
                && c.args.len() == 2
                && let Some(g @ ("jobs" | "matrix" | "steps" | "inputs")) =
                    global(&c.args[0], scope)
                && let Expr::Literal(LiteralValue::String(name)) = &c.args[1].expr
            {
                match g {
                    "jobs" => {
                        add(&mut refs.jobs, name.inner());
                        add(&mut refs.results, name.inner());
                    }
                    "steps" => add(&mut refs.steps, name.inner()),
                    "inputs" => add(&mut refs.inputs, name.inner()),
                    _ => add(&mut refs.matrix, name.inner()),
                }
                return;
            }
            if c.func_name == "changed" && c.target.is_none() {
                refs.patterns.extend(c.args.iter().map(|a| match &a.expr {
                    Expr::Literal(LiteralValue::String(p)) => Some(p.inner().to_string()),
                    _ => None,
                }));
            }
            c.target.iter().for_each(|t| walk(t, scope, refs));
            c.args.iter().for_each(|a| walk(a, scope, refs));
        }
        Expr::List(l) => l.elements.iter().for_each(|x| walk(x, scope, refs)),
        Expr::Map(m) => m.entries.iter().for_each(|en| {
            if let EntryExpr::MapEntry(me) = &en.expr {
                walk(&me.key, scope, refs);
                walk(&me.value, scope, refs);
            }
        }),
        Expr::Struct(s) => s.entries.iter().for_each(|en| {
            if let EntryExpr::StructField(f) = &en.expr {
                walk(&f.value, scope, refs);
            }
        }),
        Expr::Comprehension(c) => {
            walk(&c.iter_range, scope, refs);
            walk(&c.accu_init, scope, refs);
            let depth = scope.len();
            scope.push(c.iter_var.clone());
            scope.extend(c.iter_var2.clone());
            scope.push(c.accu_var.clone());
            walk(&c.loop_cond, scope, refs);
            walk(&c.loop_step, scope, refs);
            walk(&c.result, scope, refs);
            scope.truncate(depth);
        }
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => {}
    }
}

/// `source` with the jobs it names by short name renamed: each
/// `jobs.<short>` and `jobs["<short>"]` for which `rename` returns a name
/// becomes `jobs["<full>"]`. Everything else is kept as written: other
/// references, string literals, comprehension variables named `jobs`.
/// `None` if `source` doesn't parse (the checker reports the syntax error).
///
/// Job groups and templates name their sibling jobs by short name; the
/// pipeline stores and evaluates full names (job-groups.md, section 4).
pub fn rename_jobs(source: &str, rename: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let env = cel::Env::stdlib();
    let (ast, info) = env.parser().parse_with_source_info(source).ok()?;
    let mut edits = Vec::new();
    renames(&ast, &mut Vec::new(), &info, source, rename, &mut edits);
    // Macros can repeat a node; apply each edit once, from the end.
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    edits.dedup_by(|a, b| a.0 == b.0);
    let mut out = source.to_string();
    let mut last = usize::MAX;
    for (start, end, text) in edits {
        if end > last || !out.is_char_boundary(start) || !out.is_char_boundary(end) {
            return None;
        }
        out.replace_range(start..end, &text);
        last = start;
    }
    Some(out)
}

type Edit = (usize, usize, String);

fn quoted(name: &str) -> String {
    serde_json::Value::String(name.to_string()).to_string()
}

/// Collects the edits for [`rename_jobs`]. Offsets are the byte offsets of
/// the tokens cel-rust's parser records per node: the `.` of a select and
/// the whole literal of an index.
fn renames(
    e: &IdedExpr,
    scope: &mut Vec<String>,
    info: &cel::common::ast::SourceInfo,
    source: &str,
    rename: &dyn Fn(&str) -> Option<String>,
    edits: &mut Vec<Edit>,
) {
    let go = |e: &IdedExpr, scope: &mut Vec<String>, edits: &mut Vec<Edit>| {
        renames(e, scope, info, source, rename, edits);
    };
    match &e.expr {
        Expr::Select(s) if global(&s.operand, scope) == Some("jobs") => {
            if let Some(full) = rename(&s.field)
                && let Some((dot, _)) = info.offset_for(e.id)
                && let Some(end) = field_end(source, dot as usize, &s.field)
            {
                edits.push((dot as usize, end, format!("[{}]", quoted(&full))));
            }
        }
        Expr::Select(s) => go(&s.operand, scope, edits),
        Expr::Call(c) => {
            if c.func_name == "_[_]"
                && c.args.len() == 2
                && global(&c.args[0], scope) == Some("jobs")
                && let Expr::Literal(LiteralValue::String(name)) = &c.args[1].expr
            {
                if let Some(full) = rename(name.inner())
                    && let Some((start, stop)) = info.offset_for(c.args[1].id)
                {
                    // `stop` is the start of the token's last character, a quote.
                    edits.push((start as usize, stop as usize + 1, quoted(&full)));
                }
                return;
            }
            c.target.iter().for_each(|t| go(t, scope, edits));
            c.args.iter().for_each(|a| go(a, scope, edits));
        }
        Expr::List(l) => l.elements.iter().for_each(|x| go(x, scope, edits)),
        Expr::Map(m) => m.entries.iter().for_each(|en| {
            if let EntryExpr::MapEntry(me) = &en.expr {
                go(&me.key, scope, edits);
                go(&me.value, scope, edits);
            }
        }),
        Expr::Struct(s) => s.entries.iter().for_each(|en| {
            if let EntryExpr::StructField(f) = &en.expr {
                go(&f.value, scope, edits);
            }
        }),
        Expr::Comprehension(c) => {
            go(&c.iter_range, scope, edits);
            go(&c.accu_init, scope, edits);
            let depth = scope.len();
            scope.push(c.iter_var.clone());
            scope.extend(c.iter_var2.clone());
            scope.push(c.accu_var.clone());
            go(&c.loop_cond, scope, edits);
            go(&c.loop_step, scope, edits);
            go(&c.result, scope, edits);
            scope.truncate(depth);
        }
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => {}
    }
}

/// Where the field after the `.` at `dot` ends: past whitespace, then the
/// field as written, or quoted in backticks.
fn field_end(source: &str, dot: usize, field: &str) -> Option<usize> {
    let rest = source.get(dot + 1..)?;
    let skipped = rest.len() - rest.trim_start().len();
    let at = dot + 1 + skipped;
    let rest = &source[at..];
    if rest.starts_with(field) {
        return Some(at + field.len());
    }
    let quoted = rest.strip_prefix('`')?;
    Some(at + 1 + quoted.find('`')? + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_inputs() {
        let r = references(
            r#"inputs.toolchain == "stable" && inputs["deploy"] && [1].all(inputs, inputs > 0)"#,
        )
        .unwrap();
        assert_eq!(r.inputs, ["toolchain", "deploy"]);
        assert!(r.jobs.is_empty());
    }

    #[test]
    fn finds_changed_patterns() {
        let r = references("changed('proto/**', \"buf.yaml\") || changed(vars.dir)").unwrap();
        assert_eq!(
            r.patterns,
            [Some("proto/**".into()), Some("buf.yaml".into()), None]
        );
        assert_eq!(r.vars, ["dir"]);
    }

    #[test]
    fn finds_vars_and_jobs() {
        let r = references(
            r#"vars.a && jobs.build.result == "success" || jobs["test"].result == "x" || vars.a"#,
        )
        .unwrap();
        assert_eq!(r.vars, ["a"]);
        assert_eq!(r.jobs, ["build", "test"]);
    }

    #[test]
    fn finds_matrix_keys() {
        let r = references(r#"matrix.os == "linux" && matrix["go"] != "" && matrix.os != "x""#)
            .unwrap();
        assert_eq!(r.matrix, ["os", "go"]);
        assert!(r.vars.is_empty() && r.jobs.is_empty());
        let r = references("[1].exists(matrix, matrix.os == 1)").unwrap();
        assert_eq!(r, References::default());
    }

    #[test]
    fn ignores_strings_and_shadowing() {
        let r = references(r#""vars.x" + "jobs.y""#).unwrap();
        assert_eq!(r, References::default());
        let r = references("[1].exists(vars, vars == 1) && cel.bind(jobs, 2, jobs > 1)").unwrap();
        assert_eq!(r, References::default());
    }

    #[test]
    fn finds_job_outputs() {
        let r = references(
            r#"jobs.plan.outputs.publish && jobs["build-linux"].outputs.version != "" && jobs.plan["outputs"]["targets"].size() > 0 && jobs.test.result == "success""#,
        )
        .unwrap();
        assert_eq!(r.jobs, ["plan", "build-linux", "test"]);
        assert_eq!(r.results, ["test"], "only test is read but for its outputs");
        assert_eq!(
            r.outputs,
            [
                ("plan".to_string(), "publish".to_string()),
                ("build-linux".into(), "version".into()),
                ("plan".into(), "targets".into())
            ]
        );
        let r = references("[1].exists(jobs, jobs.plan.outputs.x == 1)").unwrap();
        assert_eq!(r, References::default());
    }

    #[test]
    fn finds_steps() {
        let r = references(
            r#"steps.scan.outputs.found && steps.build.result == "success" && steps["scan"]["outputs"]["n"] > 1"#,
        )
        .unwrap();
        assert_eq!(r.steps, ["scan", "build"]);
        assert_eq!(
            r.step_outputs,
            [
                ("scan".to_string(), "found".to_string()),
                ("scan".into(), "n".into())
            ]
        );
        assert!(r.jobs.is_empty() && r.outputs.is_empty());
        let r = references("[1].exists(steps, steps.a.outputs.x == 1)").unwrap();
        assert_eq!(r, References::default());
    }

    #[test]
    fn syntax_error_is_none() {
        assert_eq!(references("vars.a &&"), None);
    }

    fn rename(source: &str) -> Option<String> {
        rename_jobs(source, &|name| match name {
            "unit" => Some("test/unit".into()),
            "lint" => Some("lint/lint".into()),
            _ => None,
        })
    }

    #[test]
    fn renames_selects_and_indexes() {
        assert_eq!(
            rename(r#"jobs.unit.outputs.x && jobs.unit.result == "success""#).unwrap(),
            r#"jobs["test/unit"].outputs.x && jobs["test/unit"].result == "success""#
        );
        assert_eq!(
            rename(r#"jobs["unit"]["outputs"].x || jobs['lint'].result != "" "#).unwrap(),
            r#"jobs["test/unit"]["outputs"].x || jobs["lint/lint"].result != "" "#
        );
        assert_eq!(
            rename("jobs . unit.outputs.n > 1").unwrap(),
            r#"jobs ["test/unit"].outputs.n > 1"#
        );
    }

    #[test]
    fn rename_keeps_other_names() {
        let src = r#"jobs.plan.outputs.x && jobs["test/unit"].result == "y" && vars.unit"#;
        assert_eq!(rename(src).unwrap(), src);
        assert_eq!(
            rename(r#"has(jobs.unit.outputs.v) && size(jobs) > 0"#).unwrap(),
            r#"has(jobs["test/unit"].outputs.v) && size(jobs) > 0"#
        );
    }

    #[test]
    fn rename_leaves_strings_and_shadowing() {
        let src = r#""jobs.unit" + 'jobs["unit"]'"#;
        assert_eq!(rename(src).unwrap(), src);
        assert_eq!(
            rename("[1].exists(jobs, jobs.unit == 1) && jobs.unit.result != ''").unwrap(),
            r#"[1].exists(jobs, jobs.unit == 1) && jobs["test/unit"].result != ''"#
        );
        assert_eq!(
            rename("[jobs.unit].map(j, j.result).all(r, r == jobs.lint.result)").unwrap(),
            r#"[jobs["test/unit"]].map(j, j.result).all(r, r == jobs["lint/lint"].result)"#
        );
    }

    #[test]
    fn rename_counts_bytes() {
        assert_eq!(
            rename(r#""héllo ✓" == jobs.unit.outputs.s && jobs["unit"].result != "é""#).unwrap(),
            r#""héllo ✓" == jobs["test/unit"].outputs.s && jobs["test/unit"].result != "é""#
        );
    }

    #[test]
    fn rename_syntax_error_is_none() {
        assert_eq!(rename("jobs.unit &&"), None);
    }
}
