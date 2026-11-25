//! Which `vars.*`, `jobs.*` and `matrix.*` an expression reads, and the patterns its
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
            if matches!(name.as_str(), "vars" | "jobs" | "matrix")
                && !scope.iter().any(|s| s == name) =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// The job `e` names: `jobs.<job>` or `jobs["<job>"]`.
fn job_ref<'a>(e: &'a IdedExpr, scope: &[String]) -> Option<&'a str> {
    match &e.expr {
        Expr::Select(s) if global(&s.operand, scope) == Some("jobs") => Some(&s.field),
        Expr::Call(c) => index_of(c, scope, |x, scope| {
            (global(x, scope) == Some("jobs")).then_some(())
        })
        .map(|(_, name)| name),
        _ => None,
    }
}

/// The job whose outputs `e` is: `<job ref>.outputs` or `<job ref>["outputs"]`.
fn outputs_ref<'a>(e: &'a IdedExpr, scope: &[String]) -> Option<&'a str> {
    match &e.expr {
        Expr::Select(s) if s.field == "outputs" => job_ref(&s.operand, scope),
        Expr::Call(c) => index_of(c, scope, job_ref)
            .filter(|(_, key)| *key == "outputs")
            .map(|(job, _)| job),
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

fn add_output(refs: &mut References, job: &str, name: &str) {
    add(&mut refs.jobs, job);
    if !refs.outputs.iter().any(|(j, n)| j == job && n == name) {
        refs.outputs.push((job.to_string(), name.to_string()));
    }
}

fn walk(e: &IdedExpr, scope: &mut Vec<String>, refs: &mut References) {
    match &e.expr {
        Expr::Select(s) if outputs_ref(&s.operand, scope).is_some() => {
            let job = outputs_ref(&s.operand, scope).unwrap_or_default();
            add_output(refs, job, &s.field);
        }
        Expr::Call(c) if index_of(c, scope, outputs_ref).is_some() => {
            if let Some((job, name)) = index_of(c, scope, outputs_ref) {
                add_output(refs, job, name);
            }
        }
        Expr::Select(s) => match global(&s.operand, scope) {
            Some("vars") => add(&mut refs.vars, &s.field),
            Some("matrix") => add(&mut refs.matrix, &s.field),
            Some(_) => {
                add(&mut refs.jobs, &s.field);
                add(&mut refs.results, &s.field);
            }
            None => walk(&s.operand, scope, refs),
        },
        Expr::Call(c) => {
            if c.func_name == "_[_]"
                && c.args.len() == 2
                && let Some(g @ ("jobs" | "matrix")) = global(&c.args[0], scope)
                && let Expr::Literal(LiteralValue::String(name)) = &c.args[1].expr
            {
                if g == "jobs" {
                    add(&mut refs.jobs, name.inner());
                    add(&mut refs.results, name.inner());
                } else {
                    add(&mut refs.matrix, name.inner());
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn syntax_error_is_none() {
        assert_eq!(references("vars.a &&"), None);
    }
}
