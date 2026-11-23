//! Which `vars.*` and `jobs.*` an expression reads, and the patterns its
//! `changed()` calls take, from cel-rust's AST.

use cel::common::ast::{EntryExpr, Expr, IdedExpr, LiteralValue};

/// Names read as `vars.<name>` and `jobs.<name>` (or `jobs["<name>"]`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct References {
    /// `vars.<name>` references, in order of appearance, without duplicates.
    pub vars: Vec<String>,
    /// `jobs.<name>` references, in order of appearance, without duplicates.
    pub jobs: Vec<String>,
    /// The arguments of `changed()` calls, in order: the text of string
    /// literals, `None` for anything else.
    pub patterns: Vec<Option<String>>,
}

/// The references in `source`, or `None` if it doesn't parse (the checker
/// reports the syntax error). Comprehension variables named `vars` or `jobs`
/// shadow the globals.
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
            if (name == "vars" || name == "jobs") && !scope.iter().any(|s| s == name) =>
        {
            Some(name)
        }
        _ => None,
    }
}

fn walk(e: &IdedExpr, scope: &mut Vec<String>, refs: &mut References) {
    match &e.expr {
        Expr::Select(s) => match global(&s.operand, scope) {
            Some("vars") => add(&mut refs.vars, &s.field),
            Some(_) => add(&mut refs.jobs, &s.field),
            None => walk(&s.operand, scope, refs),
        },
        Expr::Call(c) => {
            if c.func_name == "_[_]"
                && c.args.len() == 2
                && global(&c.args[0], scope) == Some("jobs")
                && let Expr::Literal(LiteralValue::String(name)) = &c.args[1].expr
            {
                add(&mut refs.jobs, name.inner());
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
    fn ignores_strings_and_shadowing() {
        let r = references(r#""vars.x" + "jobs.y""#).unwrap();
        assert_eq!(r, References::default());
        let r = references("[1].exists(vars, vars == 1) && cel.bind(jobs, 2, jobs > 1)").unwrap();
        assert_eq!(r, References::default());
    }

    #[test]
    fn syntax_error_is_none() {
        assert_eq!(references("vars.a &&"), None);
    }
}
