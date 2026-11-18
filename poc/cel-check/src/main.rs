//! POC: type-check a Kiln pipeline's CEL expressions in Rust, against the
//! protobuf descriptors of kiln.v1, with cel-rust as the parser.
//!
//! Usage: cel-check [--wasm celcheck.wasm] <descriptor image> <pipeline.yaml>...
//!
//! With --wasm, cel-go's checker (compiled to WASI) checks the expressions
//! instead of the Rust checker in check.rs.

mod check;
mod wasm;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use check::{Checker, Diag, Site, Ty, VarDef};
use prost_reflect::DescriptorPool;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};

/// What an expression is used for, which decides the type it must have.
#[derive(Clone, Copy, PartialEq)]
enum Use {
    Var,
    Condition,
    Template,
}

struct Found {
    path: Vec<String>,
    source: String,
    /// Byte offset of `source` in the file.
    offset: usize,
    usage: Use,
}

#[derive(Default)]
struct Collector {
    /// (segment of this container, next index or pending key)
    stack: Vec<(String, Frame)>,
    found: Vec<Found>,
    matrix: BTreeMap<String, BTreeMap<String, Ty>>,
    needs: BTreeMap<String, Vec<String>>,
    jobs: BTreeSet<String>,
    errors: Vec<Diag>,
}

enum Frame {
    Map(Option<String>),
    Seq(usize),
}

impl Collector {
    fn path(&self) -> Vec<String> {
        self.stack.iter().skip(1).map(|(seg, _)| seg.clone()).collect()
    }
    fn segment(&self) -> String {
        match self.stack.last() {
            Some((_, Frame::Map(Some(k)))) => k.clone(),
            Some((_, Frame::Seq(i))) => i.to_string(),
            _ => String::new(),
        }
    }
    fn advance(&mut self) {
        match self.stack.last_mut() {
            Some((_, Frame::Map(k))) => *k = None,
            Some((_, Frame::Seq(i))) => *i += 1,
            None => {}
        }
    }
    fn scalar(&mut self, value: String, style: TScalarStyle, mark: Marker) {
        let mut path = self.path();
        path.push(self.segment());
        let p: Vec<&str> = path.iter().map(String::as_str).collect();
        let quote = matches!(style, TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted) as usize;
        let at = mark.index() + quote;
        match p.as_slice() {
            ["vars", _] => self.push(path, value, at, Use::Var),
            ["jobs", _, "if"] | ["jobs", _, "steps", _, "if"] => self.push(path, value, at, Use::Condition),
            ["jobs", job, "needs", _] => {
                let job = job.to_string();
                self.needs.entry(job).or_default().push(value);
            }
            ["jobs", job, "matrix", "include", _, key] | ["jobs", job, "matrix", key, _]
                if *key != "include" && *key != "exclude" =>
            {
                let t = if style != TScalarStyle::Plain {
                    Ty::String
                } else if value.parse::<i64>().is_ok() {
                    Ty::Int
                } else if value == "true" || value == "false" {
                    Ty::Bool
                } else {
                    Ty::String
                };
                let (job, key) = (job.to_string(), key.to_string());
                let slot = self.matrix.entry(job).or_default().entry(key).or_insert(t.clone());
                if std::mem::discriminant(slot) != std::mem::discriminant(&t) {
                    *slot = Ty::Dyn;
                }
            }
            _ if value.contains("${{") => {
                if p.last() == Some(&"run") {
                    self.errors.push(Diag {
                        offset: at + value.find("${{").unwrap(),
                        msg: "${{ }} isn't allowed in run:; pass values through env:".into(),
                    });
                    return;
                }
                // Each ${{ expr }} part, located in the file. Assumes a single-line
                // scalar without escapes, so value offsets equal file offsets.
                let mut rest = 0;
                while let Some(start) = value[rest..].find("${{") {
                    let open = rest + start + 3;
                    let Some(len) = value[open..].find("}}") else {
                        self.errors.push(Diag { offset: at + rest + start, msg: "unclosed ${{".into() });
                        break;
                    };
                    let src = &value[open..open + len];
                    let lead = src.len() - src.trim_start().len();
                    self.push(path.clone(), src.trim().to_string(), at + open + lead, Use::Template);
                    rest = open + len + 2;
                }
            }
            _ => {}
        }
    }
    fn push(&mut self, path: Vec<String>, source: String, offset: usize, usage: Use) {
        self.found.push(Found { path, source, offset, usage });
    }
}

impl MarkedEventReceiver for Collector {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        match ev {
            Event::Scalar(v, style, ..) => {
                if let Some((_, Frame::Map(k @ None))) = self.stack.last_mut() {
                    *k = Some(v);
                    return;
                }
                self.scalar(v, style, mark);
                self.advance();
            }
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                let seg = self.segment();
                if self.path().as_slice() == ["jobs"] {
                    self.jobs.insert(seg.clone());
                }
                let frame = if matches!(ev, Event::MappingStart(..)) { Frame::Map(None) } else { Frame::Seq(0) };
                self.stack.push((seg, frame));
            }
            Event::MappingEnd | Event::SequenceEnd => {
                self.stack.pop();
                self.advance();
            }
            _ => {}
        }
    }
}

fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
    (line, col)
}

/// `vars.<name>` references in an expression, from cel-rust's AST.
fn var_refs(e: &cel::IdedExpr, out: &mut Vec<String>) {
    use cel::common::ast::{EntryExpr, Expr};
    match &e.expr {
        Expr::Select(s) => match &s.operand.expr {
            Expr::Ident(root) if root == "vars" => out.push(s.field.clone()),
            _ => var_refs(&s.operand, out),
        },
        Expr::Call(c) => c.target.iter().map(|t| &**t).chain(&c.args).for_each(|x| var_refs(x, out)),
        Expr::List(l) => l.elements.iter().for_each(|x| var_refs(x, out)),
        Expr::Map(m) => m.entries.iter().for_each(|en| {
            if let EntryExpr::MapEntry(me) = &en.expr {
                var_refs(&me.key, out);
                var_refs(&me.value, out);
            }
        }),
        Expr::Comprehension(c) => {
            [&c.iter_range, &c.accu_init, &c.loop_cond, &c.loop_step, &c.result].into_iter().for_each(|x| var_refs(x, out))
        }
        _ => {}
    }
}

struct Outcome {
    report: Vec<String>,
    diags: Vec<Diag>,
}

fn check_rust(col: &Collector, env: &cel::Env, pool: &DescriptorPool) -> Outcome {
    let msg = |name: &str| Ty::Msg(pool.get_message_by_name(name).unwrap_or_else(|| panic!("no message {name}")));
    let mut checker = Checker::new(env);
    let mut parsed = Vec::new();
    for f in &col.found {
        match env.parser().parse_with_source_info(&f.source) {
            Ok((ast, info)) => {
                let site = Rc::new(Site::new(&ast, &info, f.offset));
                if f.usage == Use::Var {
                    checker.vars.insert(f.path[1].clone(), VarDef::new(ast.clone(), site.clone()));
                }
                parsed.push((f, ast, site));
            }
            Err(errs) => {
                for e in errs.errors {
                    // pos is a 1-based (line, column) within the expression.
                    let off = f.source.lines().take((e.pos.0 - 1).max(0) as usize).map(|l| l.len() + 1).sum::<usize>()
                        + (e.pos.1 - 1).max(0) as usize;
                    checker.diags.push(Diag { offset: f.offset + off, msg: format!("syntax error: {}", e.msg) });
                }
            }
        }
    }
    let jobs_ty = |job: Option<&str>| {
        let needs = job.and_then(|j| col.needs.get(j)).cloned().unwrap_or_default();
        let fields = needs.into_iter().map(|n| (n, msg("kiln.v1.JobResult"))).collect();
        Ty::Record("jobs (the jobs in needs)", Rc::new(fields))
    };
    let mut report = Vec::new();
    for (f, ast, site) in &parsed {
        let job = (f.path[0] == "jobs").then(|| f.path[1].as_str());
        checker.globals.clear();
        checker.globals.insert("event".into(), msg("kiln.v1.Event"));
        if f.usage != Use::Var {
            checker.globals.insert("jobs".into(), jobs_ty(job));
            if let Some(m) = job.and_then(|j| col.matrix.get(j)) {
                checker.globals.insert("matrix".into(), Ty::Record("matrix", Rc::new(m.clone())));
            }
        }
        let before = checker.diags.len();
        let t = match f.usage {
            Use::Var => checker.var(&f.path[1]).unwrap().unwrap_or(Ty::Err),
            _ => checker.check_at(ast, site.clone()),
        };
        if checker.diags.len() == before {
            if let Some(m) = usage_error(f.usage, &t.to_string()) {
                checker.diags.push(Diag { offset: f.offset, msg: m });
            }
        }
        report.push(format!("{:<28} {:<46} : {t}", f.path.join("."), f.source));
    }
    Outcome { report, diags: checker.diags }
}

/// Whether a result of type `t` fits where the expression is used.
fn usage_error(usage: Use, t: &str) -> Option<String> {
    match usage {
        Use::Condition if !matches!(t, "bool" | "dyn" | "<error>") => Some(format!("condition must be bool, not {t}")),
        Use::Template if !matches!(t, "string" | "int" | "uint" | "double" | "bool" | "dyn" | "<error>") => {
            Some(format!("{t} can't be put into a string"))
        }
        _ => None,
    }
}

fn check_wasm(col: &Collector, env: &cel::Env, go: &mut wasm::CelGo) -> Outcome {
    let mut diags = Vec::new();
    let mut report = Vec::new();
    let event = ("event".to_string(), "kiln.v1.Event".to_string());

    // Vars in dependency order, found from cel-rust's AST; cel-go then checks
    // each with the types of the vars it uses declared.
    let defs: BTreeMap<&str, &Found> =
        col.found.iter().filter(|f| f.usage == Use::Var).map(|f| (f.path[1].as_str(), f)).collect();
    let mut types: BTreeMap<String, String> = BTreeMap::new();
    fn visit(
        name: &str, defs: &BTreeMap<&str, &Found>, env: &cel::Env, go: &mut wasm::CelGo, event: &(String, String),
        types: &mut BTreeMap<String, String>, active: &mut Vec<String>, diags: &mut Vec<Diag>,
    ) {
        if types.contains_key(name) || !defs.contains_key(name) {
            return;
        }
        let f = defs[name];
        if active.iter().any(|a| a == name) {
            diags.push(Diag { offset: f.offset, msg: format!("vars.{name} depends on itself") });
            types.insert(name.to_string(), "dyn".into());
            return;
        }
        active.push(name.to_string());
        let mut refs = Vec::new();
        if let Ok(ast) = env.parser().parse(&f.source) {
            var_refs(&ast, &mut refs);
        }
        for r in &refs {
            visit(r, defs, env, go, event, types, active, diags);
        }
        active.pop();
        if types.contains_key(name) {
            return; // typed as dyn by a cycle through it
        }
        let mut decls = vec![event.clone()];
        decls.extend(types.iter().map(|(n, t)| (format!("vars.{n}"), t.clone())));
        let r = go.check(&f.source, &decls).expect("cel-go check");
        diags.extend(r.errors.iter().map(|(o, m)| Diag { offset: f.offset + o, msg: m.clone() }));
        types.insert(name.to_string(), r.ty.unwrap_or_else(|| "dyn".into()));
    }
    let mut active = Vec::new();
    for name in defs.keys() {
        visit(name, &defs, env, go, &event, &mut types, &mut active, &mut diags);
    }

    for f in &col.found {
        let (ty, cost) = if f.usage == Use::Var {
            (types[&f.path[1]].clone(), None)
        } else {
            let job = (f.path[0] == "jobs").then(|| f.path[1].as_str());
            let mut decls = vec![event.clone()];
            decls.extend(types.iter().map(|(n, t)| (format!("vars.{n}"), t.clone())));
            for n in job.and_then(|j| col.needs.get(j)).into_iter().flatten() {
                decls.push((format!("jobs.{n}"), "kiln.v1.JobResult".into()));
            }
            for (k, t) in job.and_then(|j| col.matrix.get(j)).into_iter().flatten() {
                decls.push((format!("matrix.{k}"), t.to_string()));
            }
            let r = go.check(&f.source, &decls).expect("cel-go check");
            diags.extend(r.errors.iter().map(|(o, m)| Diag { offset: f.offset + o, msg: m.clone() }));
            let ty = r.ty.clone().unwrap_or_else(|| "<error>".into());
            if r.errors.is_empty() {
                if let Some(m) = usage_error(f.usage, &ty) {
                    diags.push(Diag { offset: f.offset, msg: m });
                }
            }
            (ty, r.ty.map(|_| r.cost))
        };
        let cost = cost.map(|(lo, hi)| format!("  cost {lo}..{hi}")).unwrap_or_default();
        report.push(format!("{:<28} {:<46} : {ty}{cost}", f.path.join("."), f.source));
    }
    Outcome { report, diags }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let wasm_path = match args.iter().position(|a| a == "--wasm") {
        Some(i) => {
            let p = args.remove(i + 1);
            args.remove(i);
            Some(p)
        }
        None => None,
    };
    if args.len() < 2 {
        eprintln!("usage: cel-check [--wasm celcheck.wasm] <descriptor image> <pipeline.yaml>...");
        std::process::exit(2);
    }
    let descriptors = std::fs::read(&args[0]).expect("read descriptors");
    let pool = DescriptorPool::decode(descriptors.as_slice()).expect("decode descriptors");

    let mut env = cel::Env::stdlib();
    cel::extensions::strings(&mut env).unwrap();
    cel::extensions::bindings(&mut env).unwrap();

    let mut go = wasm_path.map(|p| {
        let (go, t) = wasm::CelGo::load(Path::new(&p), &descriptors).expect("load cel-go module");
        let how = if t.from_cache { "loaded cached .cwasm" } else { "compiled module (Cranelift)" };
        eprintln!("cel-go wasm: {how} in {:?}, instantiate + Go init + cel env in {:?}", t.compile, t.init);
        go
    });

    let mut failed = false;
    let mut checking = Duration::ZERO;
    let mut count = 0;
    for path in &args[1..] {
        let text = std::fs::read_to_string(path).expect("read pipeline");
        let mut col = Collector::default();
        if let Err(e) = Parser::new_from_str(&text).load(&mut col, false) {
            eprintln!("{path}: {e}");
            failed = true;
            continue;
        }
        let t = Instant::now();
        let outcome = match go.as_mut() {
            Some(go) => check_wasm(&col, &env, go),
            None => check_rust(&col, &env, &pool),
        };
        checking += t.elapsed();
        count += col.found.len();

        for (job, needs) in &col.needs {
            for n in needs {
                if !col.jobs.contains(n) {
                    let hint = check::suggest(n, col.jobs.iter().map(String::as_str));
                    eprintln!("{path}: jobs.{job}.needs: no job '{n}'{hint}");
                    failed = true;
                }
            }
        }
        println!("== {path}");
        for line in &outcome.report {
            println!("  {line}");
        }
        let mut diags: Vec<Diag> = col.errors.into_iter().chain(outcome.diags).collect();
        diags.sort_by_key(|d| d.offset);
        for d in &diags {
            let (l, c) = line_col(&text, d.offset);
            println!("{path}:{l}:{c}: {}", d.msg);
        }
        failed |= !diags.is_empty();
    }
    eprintln!("checked {count} expressions in {checking:?}");
    std::process::exit(failed as i32);
}
