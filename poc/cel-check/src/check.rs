//! A narrow CEL type checker over cel-rust's AST.
//!
//! Argument types come from cel-rust's own function declarations. cel-rust
//! declares most results as `dyn` and doesn't declare operators at all, so
//! result types and operators come from the tables here.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::rc::Rc;

use cel::common::ast::{EntryExpr, Expr, IdedExpr, LiteralValue, SourceInfo};
use cel::common::types::{Kind, Type};
use prost_reflect::{FieldDescriptor, Kind as PKind, MessageDescriptor};

#[derive(Clone, Debug)]
pub enum Ty {
    Dyn,
    /// An expression that already failed to check: accepted everywhere, so
    /// one mistake reports one error.
    Err,
    Null,
    Bool,
    Int,
    UInt,
    Double,
    String,
    Bytes,
    Timestamp,
    Duration,
    Type,
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Msg(MessageDescriptor),
    /// A record with a fixed set of named fields: `vars`, `matrix`, `jobs`.
    Record(&'static str, Rc<BTreeMap<String, Ty>>),
    Param(String),
    Opaque(String),
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Dyn => write!(f, "dyn"),
            Ty::Err => write!(f, "<error>"),
            Ty::Null => write!(f, "null_type"),
            Ty::Bool => write!(f, "bool"),
            Ty::Int => write!(f, "int"),
            Ty::UInt => write!(f, "uint"),
            Ty::Double => write!(f, "double"),
            Ty::String => write!(f, "string"),
            Ty::Bytes => write!(f, "bytes"),
            Ty::Timestamp => write!(f, "google.protobuf.Timestamp"),
            Ty::Duration => write!(f, "google.protobuf.Duration"),
            Ty::Type => write!(f, "type"),
            Ty::List(e) => write!(f, "list({e})"),
            Ty::Map(k, v) => write!(f, "map({k}, {v})"),
            Ty::Msg(m) => write!(f, "{}", m.full_name()),
            Ty::Record(name, _) => write!(f, "{name}"),
            Ty::Param(p) => write!(f, "{p}"),
            Ty::Opaque(n) => write!(f, "{n}"),
        }
    }
}

impl Ty {
    fn loose(&self) -> bool {
        matches!(self, Ty::Dyn | Ty::Err)
    }
    fn numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::UInt | Ty::Double)
    }
}

/// Same type, treating `dyn` as compatible with everything.
fn same(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        _ if a.loose() || b.loose() => true,
        (Ty::List(x), Ty::List(y)) => same(x, y),
        (Ty::Map(k1, v1), Ty::Map(k2, v2)) => same(k1, k2) && same(v1, v2),
        (Ty::Msg(x), Ty::Msg(y)) => x.full_name() == y.full_name(),
        (Ty::Record(x, _), Ty::Record(y, _)) => x == y,
        (Ty::Opaque(x), Ty::Opaque(y)) | (Ty::Param(x), Ty::Param(y)) => x == y,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// The more specific of two compatible types.
fn join(a: &Ty, b: &Ty) -> Option<Ty> {
    if !same(a, b) {
        return None;
    }
    Some(match (a, b) {
        (Ty::Err, _) | (_, Ty::Err) => Ty::Err,
        (Ty::Dyn, t) | (t, Ty::Dyn) => t.clone(),
        (Ty::List(x), Ty::List(y)) => Ty::List(Box::new(join(x, y)?)),
        (Ty::Map(k1, v1), Ty::Map(k2, v2)) => Ty::Map(Box::new(join(k1, k2)?), Box::new(join(v1, v2)?)),
        (t, _) => t.clone(),
    })
}

fn from_cel(t: &Type) -> Ty {
    let mut params = t.parameters().map(from_cel);
    match t.kind() {
        Kind::Boolean => Ty::Bool,
        Kind::Int => Ty::Int,
        Kind::UInt => Ty::UInt,
        Kind::Double => Ty::Double,
        Kind::String => Ty::String,
        Kind::Bytes => Ty::Bytes,
        Kind::NullType => Ty::Null,
        Kind::Timestamp => Ty::Timestamp,
        Kind::Duration => Ty::Duration,
        Kind::Type => Ty::Type,
        Kind::List => Ty::List(Box::new(params.next().unwrap_or(Ty::Dyn))),
        Kind::Map => {
            let k = params.next().unwrap_or(Ty::Dyn);
            Ty::Map(Box::new(k), Box::new(params.next().unwrap_or(Ty::Dyn)))
        }
        Kind::TypeParam => Ty::Param(t.name().to_string()),
        Kind::Opaque => Ty::Opaque(t.name().to_string()),
        _ => Ty::Dyn,
    }
}

/// Matches an argument against a declared parameter type, binding type parameters.
fn unify(param: &Ty, arg: &Ty, binds: &mut HashMap<String, Ty>) -> bool {
    match (param, arg) {
        (Ty::Param(p), _) => match binds.get(p).cloned() {
            Some(bound) => match join(&bound, arg) {
                Some(j) => {
                    binds.insert(p.clone(), j);
                    true
                }
                None => false,
            },
            None => {
                binds.insert(p.clone(), arg.clone());
                true
            }
        },
        (_, a) if a.loose() => true,
        (Ty::Dyn, _) => true,
        // Records act as maps from field name to a value of any type.
        (Ty::Map(k, v), Ty::Record(..)) => unify(k, &Ty::String, binds) && unify(v, &Ty::Dyn, binds),
        (Ty::List(p), Ty::List(a)) => unify(p, a, binds),
        (Ty::Map(pk, pv), Ty::Map(ak, av)) => unify(pk, ak, binds) && unify(pv, av, binds),
        _ => same(param, arg),
    }
}

fn subst(t: &Ty, binds: &HashMap<String, Ty>) -> Ty {
    match t {
        Ty::Param(p) => binds.get(p).cloned().unwrap_or(Ty::Dyn),
        Ty::List(e) => Ty::List(Box::new(subst(e, binds))),
        Ty::Map(k, v) => Ty::Map(Box::new(subst(k, binds)), Box::new(subst(v, binds))),
        t => t.clone(),
    }
}

/// Result types of standard and `strings` extension functions, which cel-rust
/// declares as `dyn`.
fn result_override(name: &str) -> Option<Ty> {
    Some(match name {
        "startsWith" | "endsWith" | "contains" | "matches" | "bool" => Ty::Bool,
        "size" | "int" | "indexOf" | "lastIndexOf" => Ty::Int,
        "uint" => Ty::UInt,
        "double" => Ty::Double,
        "string" | "substring" | "lowerAscii" | "upperAscii" | "trim" | "replace" | "charAt" | "join"
        | "format" | "reverse" | "quote" => Ty::String,
        "split" => Ty::List(Box::new(Ty::String)),
        "timestamp" => Ty::Timestamp,
        "duration" => Ty::Duration,
        "type" => Ty::Type,
        _ => return None,
    })
}

/// Functions offered as suggestions for a misspelled call.
const KNOWN_FUNCTIONS: &[&str] = &[
    "startsWith", "endsWith", "contains", "matches", "size", "int", "uint", "double", "string",
    "bool", "substring", "lowerAscii", "upperAscii", "trim", "replace", "charAt", "join", "split",
    "indexOf", "lastIndexOf", "format", "reverse", "quote", "timestamp", "duration", "type", "dyn",
    "exists", "all", "exists_one", "map", "filter", "has",
];

pub fn field_ty(f: &FieldDescriptor) -> Ty {
    fn scalar(k: PKind) -> Ty {
        match k {
            PKind::Double | PKind::Float => Ty::Double,
            PKind::Int32 | PKind::Int64 | PKind::Sint32 | PKind::Sint64 | PKind::Sfixed32 | PKind::Sfixed64 => Ty::Int,
            PKind::Uint32 | PKind::Uint64 | PKind::Fixed32 | PKind::Fixed64 => Ty::UInt,
            PKind::Bool => Ty::Bool,
            PKind::String => Ty::String,
            PKind::Bytes => Ty::Bytes,
            PKind::Enum(_) => Ty::Int,
            PKind::Message(m) => match m.full_name() {
                "google.protobuf.Timestamp" => Ty::Timestamp,
                "google.protobuf.Duration" => Ty::Duration,
                _ => Ty::Msg(m),
            },
        }
    }
    if f.is_map() {
        let PKind::Message(entry) = f.kind() else { unreachable!() };
        let k = scalar(entry.map_entry_key_field().kind());
        let v = scalar(entry.map_entry_value_field().kind());
        Ty::Map(Box::new(k), Box::new(v))
    } else if f.is_list() {
        Ty::List(Box::new(scalar(f.kind())))
    } else {
        scalar(f.kind())
    }
}

fn lev(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + (ca != *cb) as usize).min(row[j] + 1).min(row[j + 1] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// "; did you mean 'x'?" for the closest candidate, if it is close.
pub fn suggest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> String {
    let best = candidates
        .into_iter()
        .map(|c| (lev(word, c), c))
        .filter(|(d, c)| *d <= 2.max(c.len() / 3))
        .min();
    match best {
        Some((_, c)) => format!("; did you mean '{c}'?"),
        None => String::new(),
    }
}

/// A located error: byte offset in the pipeline file, and message.
pub struct Diag {
    pub offset: usize,
    pub msg: String,
}

/// Where an expression's node ids are in the pipeline file.
pub struct Site {
    offsets: HashMap<u64, usize>,
    base: usize,
}

impl Site {
    pub fn new(expr: &IdedExpr, info: &SourceInfo, base: usize) -> Site {
        fn walk(e: &IdedExpr, info: &SourceInfo, out: &mut HashMap<u64, usize>) {
            if let Some((start, _)) = info.offset_for(e.id) {
                out.insert(e.id, start as usize);
            }
            match &e.expr {
                Expr::Call(c) => {
                    c.target.iter().for_each(|t| walk(t, info, out));
                    c.args.iter().for_each(|a| walk(a, info, out));
                }
                Expr::Select(s) => walk(&s.operand, info, out),
                Expr::List(l) => l.elements.iter().for_each(|x| walk(x, info, out)),
                Expr::Map(m) => m.entries.iter().for_each(|en| {
                    if let EntryExpr::MapEntry(me) = &en.expr {
                        walk(&me.key, info, out);
                        walk(&me.value, info, out);
                    }
                }),
                Expr::Comprehension(c) => {
                    for x in [&c.iter_range, &c.accu_init, &c.loop_cond, &c.loop_step, &c.result] {
                        walk(x, info, out);
                    }
                }
                _ => {}
            }
        }
        let mut offsets = HashMap::new();
        walk(expr, info, &mut offsets);
        Site { offsets, base }
    }
}

pub struct VarDef {
    pub ast: IdedExpr,
    pub site: Rc<Site>,
    state: VarState,
}

#[derive(Clone)]
enum VarState {
    Unchecked,
    InProgress,
    Done(Ty),
}

impl VarDef {
    pub fn new(ast: IdedExpr, site: Rc<Site>) -> VarDef {
        VarDef { ast, site, state: VarState::Unchecked }
    }
}

pub struct Checker<'e> {
    env: &'e cel::Env,
    /// Variables of the expression being checked, besides `vars`.
    pub globals: BTreeMap<String, Ty>,
    pub vars: BTreeMap<String, VarDef>,
    pub diags: Vec<Diag>,
    sites: Vec<Rc<Site>>,
}

impl<'e> Checker<'e> {
    pub fn new(env: &'e cel::Env) -> Self {
        Checker { env, globals: BTreeMap::new(), vars: BTreeMap::new(), diags: Vec::new(), sites: Vec::new() }
    }

    fn error(&mut self, id: u64, msg: String) -> Ty {
        self.error_before(id, 0, msg)
    }

    /// An error `back` bytes before the node's position: a call's position is
    /// its `(`, so `back` is the function name's length.
    fn error_before(&mut self, id: u64, back: usize, msg: String) -> Ty {
        let site = self.sites.last().unwrap();
        let off = site.offsets.get(&id).copied().unwrap_or(0).saturating_sub(back);
        self.diags.push(Diag { offset: site.base + off, msg });
        Ty::Err
    }

    pub fn check_at(&mut self, e: &IdedExpr, site: Rc<Site>) -> Ty {
        self.sites.push(site);
        let t = self.check(e, &mut Vec::new());
        self.sites.pop();
        t
    }

    /// Type of `vars.<name>`, checking the var on first use.
    pub fn var(&mut self, name: &str) -> Option<Result<Ty, ()>> {
        let def = self.vars.get_mut(name)?;
        match def.state.clone() {
            VarState::Done(t) => Some(Ok(t)),
            VarState::InProgress => Some(Err(())),
            VarState::Unchecked => {
                def.state = VarState::InProgress;
                // The AST is moved out while checking, so the checker can be
                // borrowed mutably. Vars see no job-level globals.
                let ast = std::mem::take(&mut def.ast);
                let site = def.site.clone();
                let saved = std::mem::take(&mut self.globals);
                self.globals.insert("event".into(), saved["event"].clone());
                let t = self.check_at(&ast, site);
                self.globals = saved;
                let def = self.vars.get_mut(name).unwrap();
                def.ast = ast;
                def.state = VarState::Done(t.clone());
                Some(Ok(t))
            }
        }
    }

    fn check(&mut self, e: &IdedExpr, scope: &mut Vec<(String, Ty)>) -> Ty {
        match &e.expr {
            Expr::Literal(l) => match l {
                LiteralValue::Boolean(_) => Ty::Bool,
                LiteralValue::Bytes(_) => Ty::Bytes,
                LiteralValue::Double(_) => Ty::Double,
                LiteralValue::Int(_) => Ty::Int,
                LiteralValue::Null => Ty::Null,
                LiteralValue::String(_) => Ty::String,
                LiteralValue::UInt(_) => Ty::UInt,
            },
            Expr::Ident(name) => self.ident(e.id, name, scope),
            Expr::Select(s) => {
                if let Expr::Ident(root) = &s.operand.expr {
                    if root == "vars" && !scope.iter().any(|(n, _)| n == "vars") {
                        let t = match self.var(&s.field) {
                            Some(Ok(t)) => t,
                            Some(Err(())) => self.error(e.id, format!("vars.{} depends on itself", s.field)),
                            None => {
                                let hint = suggest(&s.field, self.vars.keys().map(String::as_str));
                                self.error(e.id, format!("undefined variable 'vars.{}'{hint}", s.field))
                            }
                        };
                        return if s.test { Ty::Bool } else { t };
                    }
                }
                let operand = self.check(&s.operand, scope);
                let t = self.select(e.id, &operand, &s.field);
                if s.test { Ty::Bool } else { t }
            }
            Expr::Call(c) => {
                let target = c.target.as_ref().map(|t| self.check(t, scope));
                let args: Vec<Ty> = c.args.iter().map(|a| self.check(a, scope)).collect();
                self.call(e.id, &c.func_name, target, args)
            }
            Expr::Comprehension(c) => {
                let range = self.check(&c.iter_range, scope);
                let (v1, v2) = match &range {
                    Ty::List(el) => match c.iter_var2 {
                        Some(_) => (Ty::Int, (**el).clone()),
                        None => ((**el).clone(), Ty::Dyn),
                    },
                    Ty::Map(k, v) => ((**k).clone(), (**v).clone()),
                    Ty::Record(_, fields) => {
                        let v = fields.values().cloned().reduce(|a, b| join(&a, &b).unwrap_or(Ty::Dyn));
                        (Ty::String, v.unwrap_or(Ty::Dyn))
                    }
                    t if t.loose() => (Ty::Dyn, Ty::Dyn),
                    t => {
                        let t = t.clone();
                        (self.error(c.iter_range.id, format!("can't iterate over {t}")), Ty::Err)
                    }
                };
                let accu = self.check(&c.accu_init, scope);
                let depth = scope.len();
                scope.push((c.iter_var.clone(), v1));
                if let Some(v) = &c.iter_var2 {
                    scope.push((v.clone(), v2));
                }
                scope.push((c.accu_var.clone(), accu.clone()));
                self.check(&c.loop_cond, scope);
                let step = self.check(&c.loop_step, scope);
                // An empty list or map accumulator gets its element type from the step.
                let accu = join(&accu, &step).unwrap_or(accu);
                scope.last_mut().unwrap().1 = accu;
                let result = self.check(&c.result, scope);
                scope.truncate(depth);
                result
            }
            Expr::List(l) => {
                let mut el = Ty::Dyn;
                let mut mixed = false;
                for x in &l.elements {
                    let t = self.check(x, scope);
                    match join(&el, &t) {
                        Some(j) => el = j,
                        None => mixed = true,
                    }
                }
                Ty::List(Box::new(if mixed { Ty::Dyn } else { el }))
            }
            Expr::Map(m) => {
                let (mut kt, mut vt) = (Ty::Dyn, Ty::Dyn);
                for en in &m.entries {
                    if let EntryExpr::MapEntry(me) = &en.expr {
                        let k = self.check(&me.key, scope);
                        let v = self.check(&me.value, scope);
                        kt = join(&kt, &k).unwrap_or(Ty::Dyn);
                        vt = join(&vt, &v).unwrap_or(Ty::Dyn);
                    }
                }
                Ty::Map(Box::new(kt), Box::new(vt))
            }
            Expr::Struct(s) => self.error(e.id, format!("struct literals aren't supported: '{}'", s.type_name)),
            Expr::Unspecified => Ty::Err,
        }
    }

    fn ident(&mut self, id: u64, name: &str, scope: &[(String, Ty)]) -> Ty {
        if let Some((_, t)) = scope.iter().rev().find(|(n, _)| n == name) {
            return t.clone();
        }
        if let Some(t) = self.globals.get(name) {
            return t.clone();
        }
        if name == "vars" {
            return self.error(id, "use 'vars.<name>' to read a variable".into());
        }
        let candidates: Vec<String> = scope.iter().map(|(n, _)| n.clone()).chain(self.globals.keys().cloned()).collect();
        let hint = suggest(name, candidates.iter().map(String::as_str));
        self.error(id, format!("undeclared reference to '{name}'{hint}"))
    }

    fn select(&mut self, id: u64, operand: &Ty, field: &str) -> Ty {
        match operand {
            t if t.loose() => t.clone(),
            Ty::Msg(m) => match m.get_field_by_name(field) {
                Some(f) => field_ty(&f),
                None => {
                    let names: Vec<String> = m.fields().map(|f| f.name().to_string()).collect();
                    let hint = suggest(field, names.iter().map(String::as_str));
                    self.error(id, format!("{} has no field '{field}'{hint}", m.full_name()))
                }
            },
            Ty::Record(name, fields) => match fields.get(field) {
                Some(t) => t.clone(),
                None => {
                    let hint = suggest(field, fields.keys().map(String::as_str));
                    let known = if fields.is_empty() {
                        String::new()
                    } else {
                        format!(" (has: {})", fields.keys().cloned().collect::<Vec<_>>().join(", "))
                    };
                    self.error(id, format!("{name} has no '{field}'{hint}{known}"))
                }
            },
            Ty::Map(k, v) if same(k, &Ty::String) => (**v).clone(),
            t => {
                let t = t.clone();
                self.error(id, format!("{t} has no fields, so '.{field}' is invalid"))
            }
        }
    }

    fn call(&mut self, id: u64, name: &str, target: Option<Ty>, args: Vec<Ty>) -> Ty {
        let bad = |c: &mut Self, op: &str, args: &[Ty]| {
            let list = args.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", ");
            c.error(id, format!("no matching overload for '{op}' applied to ({list})"))
        };
        let both = |args: &[Ty]| (args[0].clone(), args[1].clone());
        match name {
            "_&&_" | "_||_" | "!_" | "@not_strictly_false" => {
                if args.iter().all(|a| same(a, &Ty::Bool)) {
                    Ty::Bool
                } else {
                    bad(self, &name.replace('_', ""), &args)
                }
            }
            "_?_:_" => {
                if !same(&args[0], &Ty::Bool) {
                    let t = args[0].clone();
                    return self.error(id, format!("condition of '?:' must be bool, not {t}"));
                }
                match join(&args[1], &args[2]) {
                    Some(t) => t,
                    None => {
                        let (a, b) = (args[1].clone(), args[2].clone());
                        self.error(id, format!("branches of '?:' have different types: {a} and {b}"))
                    }
                }
            }
            "_==_" | "_!=_" => {
                let (a, b) = both(&args);
                if same(&a, &b) || (a.numeric() && b.numeric()) || matches!(b, Ty::Null) || matches!(a, Ty::Null) {
                    Ty::Bool
                } else {
                    bad(self, &name.replace('_', ""), &args)
                }
            }
            "_<_" | "_<=_" | "_>_" | "_>=_" => {
                let (a, b) = both(&args);
                let ordered = matches!(a, Ty::String | Ty::Bytes | Ty::Bool | Ty::Timestamp | Ty::Duration) || a.loose();
                if (a.numeric() && b.numeric()) || (ordered && same(&a, &b)) || b.loose() && (ordered || a.numeric()) {
                    Ty::Bool
                } else {
                    bad(self, &name.replace('_', ""), &args)
                }
            }
            "_+_" => {
                let (a, b) = both(&args);
                match (&a, &b) {
                    (Ty::Timestamp, Ty::Duration) | (Ty::Duration, Ty::Timestamp) => Ty::Timestamp,
                    (Ty::List(x), Ty::List(y)) => Ty::List(Box::new(join(x, y).unwrap_or(Ty::Dyn))),
                    _ if matches!(a, Ty::Int | Ty::UInt | Ty::Double | Ty::String | Ty::Bytes | Ty::Duration) || a.loose() => {
                        match join(&a, &b) {
                            Some(t) => t,
                            None => bad(self, "+", &args),
                        }
                    }
                    _ => bad(self, "+", &args),
                }
            }
            "_-_" | "_*_" | "_/_" | "_%_" => {
                let (a, b) = both(&args);
                match join(&a, &b) {
                    Some(t) if t.numeric() || t.loose() => t,
                    Some(Ty::Duration) if name == "_-_" => Ty::Duration,
                    _ if name == "_-_" && matches!((&a, &b), (Ty::Timestamp, Ty::Timestamp)) => Ty::Duration,
                    _ if name == "_-_" && matches!((&a, &b), (Ty::Timestamp, Ty::Duration)) => Ty::Timestamp,
                    _ => bad(self, &name.replace('_', ""), &args),
                }
            }
            "-_" => match &args[0] {
                Ty::Int | Ty::Double | Ty::Duration => args[0].clone(),
                t if t.loose() => t.clone(),
                _ => bad(self, "-", &args),
            },
            "_[_]" => {
                let (c, k) = both(&args);
                match &c {
                    Ty::List(el) if same(&k, &Ty::Int) || same(&k, &Ty::UInt) => (**el).clone(),
                    Ty::Map(kt, vt) if same(kt, &k) => (**vt).clone(),
                    Ty::Record(_, _) if same(&k, &Ty::String) => Ty::Dyn,
                    t if t.loose() => t.clone(),
                    _ => bad(self, "[]", &args),
                }
            }
            "@in" => {
                let (el, c) = both(&args);
                match &c {
                    Ty::List(t) | Ty::Map(t, _) if same(t, &el) => Ty::Bool,
                    Ty::Record(..) if same(&el, &Ty::String) => Ty::Bool,
                    t if t.loose() => Ty::Bool,
                    _ => bad(self, "in", &args),
                }
            }
            _ => self.function(id, name, target, args),
        }
    }

    fn function(&mut self, id: u64, name: &str, target: Option<Ty>, args: Vec<Ty>) -> Ty {
        let member = target.is_some();
        let all: Vec<Ty> = target.into_iter().chain(args).collect();
        let Some(decl) = self.env.function(name) else {
            let hint = suggest(name, KNOWN_FUNCTIONS.iter().copied());
            return self.error_before(id, name.len(), format!("undeclared function '{name}'{hint}"));
        };
        let mut result: Option<Ty> = None;
        for o in decl.overloads() {
            if o.is_member_function() != member || o.arg_types().len() != all.len() {
                continue;
            }
            let mut binds = HashMap::new();
            if o.arg_types().zip(&all).all(|(p, a)| unify(&from_cel(p), a, &mut binds)) {
                let r = subst(&from_cel(o.result_type()), &binds);
                result = Some(match result {
                    None => r,
                    Some(prev) => join(&prev, &r).unwrap_or(Ty::Dyn),
                });
            }
        }
        match result {
            Some(r) => match (result_override(name), &r) {
                (Some(o), Ty::Dyn) => o,
                _ => r,
            },
            None => {
                let (recv, rest) = if member { (format!("{}.", all[0]), &all[1..]) } else { (String::new(), &all[..]) };
                let list = rest.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", ");
                self.error_before(id, name.len(), format!("no matching overload for '{recv}{name}({list})'"))
            }
        }
    }
}
