//! Job groups (design/job-groups.md): a pipeline job with `from:` takes
//! its jobs from files under `.hod/jobs/`, named `<group>/<job>`. The
//! entry's `needs`, `if` and `matrix` apply to each of them, and inside the
//! files a sibling is named by its short name.

use std::collections::HashMap;
use std::rc::Rc;

use hod_proto::hod::v1 as ir;

use super::names::{did_you_mean, is_job_name};
use super::template::{Caller, Via};
use super::{
    CALLER_KEYS, Compiler, Entry, GROUP_FILE_KEYS, GROUP_KEYS, JOB_FUTURE, JOB_KEYS, Matrix, Want,
};
use crate::diag::Pos;
use crate::files::FileKind;
use crate::yaml::{self, Kind};

/// Most group files one pipeline may use.
pub const MAX_GROUP_FILES: usize = 64;

/// Largest group file, in bytes: the pipeline file's own limit.
pub const MAX_GROUP_FILE_BYTES: usize = 1 << 20;

/// Where group files live.
const GROUP_DIR: &str = ".hod/jobs/";

/// A group file, read once however many groups use it.
pub(super) struct GroupFile {
    /// Its path in the repository, with links followed: where its
    /// problems are reported.
    pub path: String,
    pub src: String,
    /// Its jobs, as written.
    pub jobs: Vec<Entry>,
}

/// A pipeline job with `from:`, read before any job compiles.
#[derive(Clone)]
pub(super) struct Group {
    /// Each file, as written in `from:` (normalised, with `./`).
    pub files: Vec<(String, Rc<GroupFile>)>,
    /// Each job, as (its file's index, the job as written, its full name).
    pub jobs: Vec<(usize, Entry, String)>,
}

impl Group {
    /// Each job's short name, to its full name.
    fn siblings(&self) -> HashMap<String, String> {
        self.jobs
            .iter()
            .map(|(_, e, full)| (e.key.clone(), full.clone()))
            .collect()
    }
}

/// Why a `from:` path can't name a group file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupPathError {
    /// It doesn't start with `./`.
    NotFromRoot(String),
    /// It uses `..`.
    Parent(String),
    /// It isn't under `.hod/jobs/`.
    OutsideJobs(String),
    /// It isn't a `.yaml` or `.yml` file.
    NotYaml(String),
}

impl std::fmt::Display for GroupPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFromRoot(p) => write!(
                f,
                "{p:?}: write a group file's path from the repository root, starting with ./, such as ./.hod/jobs/test.yaml"
            ),
            Self::Parent(p) => write!(f, "{p:?}: a group file's path can't use \"..\""),
            Self::OutsideJobs(p) => write!(
                f,
                "{p:?}: group files are under ./{GROUP_DIR}, such as ./.hod/jobs/test.yaml"
            ),
            Self::NotYaml(p) => write!(f, "{p:?}: a group file is a .yaml or .yml file"),
        }
    }
}

impl std::error::Error for GroupPathError {}

/// A `from:` path, normalised and without `./`: `./.hod//jobs/a.yaml` is
/// `.hod/jobs/a.yaml`.
pub fn group_path(written: &str) -> Result<String, GroupPathError> {
    let Some(rest) = written.strip_prefix("./") else {
        return Err(GroupPathError::NotFromRoot(written.to_string()));
    };
    let mut parts = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(GroupPathError::Parent(written.to_string())),
            s => parts.push(s),
        }
    }
    let path = parts.join("/");
    if !path.starts_with(GROUP_DIR) || parts.len() < 3 {
        return Err(GroupPathError::OutsideJobs(written.to_string()));
    }
    let name = parts.last().copied().unwrap_or_default();
    let stem = name
        .strip_suffix(".yaml")
        .or_else(|| name.strip_suffix(".yml"));
    if stem.is_none_or(str::is_empty) {
        return Err(GroupPathError::NotYaml(written.to_string()));
    }
    Ok(path)
}

impl Compiler<'_> {
    /// For a pipeline job with `from:`: reads its files, and records the
    /// jobs it makes and their outputs, for the jobs that need them. False
    /// if the job has no `from:`.
    pub(super) fn group_names(&mut self, e: &Entry) -> bool {
        let Some(from) = e.value.get("from") else {
            return false;
        };
        let what = format!("job {}", e.key);
        let mut group = Group {
            files: Vec::new(),
            jobs: Vec::new(),
        };
        if let Some(uses) = e.value.get("uses") {
            self.diags.add(
                uses.pos,
                format!(
                    "{what}: from: and uses: can't be on one job: from: takes your own jobs from files under ./{GROUP_DIR}, uses: calls a template component"
                ),
            );
            self.groups.insert(e.key.clone(), group);
            return true;
        }
        let paths: Vec<(String, Pos)> = match &from.kind {
            Kind::Seq(items) if !items.is_empty() => items
                .iter()
                .filter_map(|n| Some((self.scalar(n, &format!("{what}: from item"))?, n.pos)))
                .collect(),
            Kind::Seq(_) => {
                self.diags
                    .add(from.pos, format!("{what}: from: name at least one file"));
                Vec::new()
            }
            _ => self
                .scalar(from, &format!("{what}: from"))
                .map(|p| (p, from.pos))
                .into_iter()
                .collect(),
        };
        let mut seen: Vec<String> = Vec::new();
        let mut defined: HashMap<String, String> = HashMap::new();
        for (written, pos) in paths {
            let path = match group_path(&written) {
                Ok(p) => p,
                Err(msg) => {
                    self.diags.add(pos, format!("{what}: from: {msg}"));
                    continue;
                }
            };
            let shown = format!("./{path}");
            if seen.contains(&path) {
                self.diags
                    .add(pos, format!("{what}: from: {shown} is listed twice"));
                continue;
            }
            seen.push(path.clone());
            let Some(file) = self.group_file(&path, pos, &what) else {
                continue;
            };
            if file.jobs.is_empty() {
                self.diags
                    .add(pos, format!("{what}: from: {shown} has no jobs"));
                continue;
            }
            let index = group.files.len();
            for j in &file.jobs {
                if let Some(first) = defined.get(&j.key) {
                    let msg = format!(
                        "{what}: job {:?} is in both {first} and {shown}; a group's job names are unique across its files",
                        j.key
                    );
                    self.in_file(&file.path, file.src.clone(), |c| {
                        c.diags.add(j.key_pos, msg)
                    });
                    continue;
                }
                defined.insert(j.key.clone(), shown.clone());
                let full = format!("{}/{}", e.key, j.key);
                self.job_outputs
                    .insert(full.clone(), super::declared_outputs(&j.value));
                self.job_names.push(full.clone());
                group.jobs.push((index, j.clone(), full));
            }
            group.files.push((shown, file));
        }
        self.groups.insert(e.key.clone(), group);
        true
    }

    /// The group file at `path` (normalised, under `.hod/jobs/`), read and
    /// checked once; `None` after reporting why it can't be used.
    fn group_file(&mut self, path: &str, pos: Pos, what: &str) -> Option<Rc<GroupFile>> {
        let shown = format!("./{path}");
        let real = match crate::files::resolve(self.files, path) {
            Err(e) => {
                self.diags.add(pos, format!("{what}: from: {e}"));
                return None;
            }
            Ok(None) => {
                self.diags
                    .add(pos, format!("{what}: from: {shown} doesn't exist"));
                return None;
            }
            Ok(Some((_, FileKind::Dir | FileKind::Link))) => {
                self.diags.add(
                    pos,
                    format!("{what}: from: {shown} isn't a file; name each file of the group"),
                );
                return None;
            }
            Ok(Some((real, _))) if !real.starts_with(GROUP_DIR) => {
                self.diags.add(
                    pos,
                    format!(
                        "{what}: from: {shown} links to {real}, outside ./{GROUP_DIR}; group files are under ./{GROUP_DIR}"
                    ),
                );
                return None;
            }
            Ok(Some((real, _))) => real,
        };
        if let Some(f) = self.group_files.get(&real) {
            return f.clone();
        }
        if self.group_files.len() >= MAX_GROUP_FILES {
            self.diags.add(
                pos,
                format!("{what}: from: a pipeline can use at most {MAX_GROUP_FILES} group files"),
            );
            return None;
        }
        let file = self.read_group_file(&real, pos, what);
        self.group_files.insert(real, file.clone());
        file
    }

    fn read_group_file(&mut self, real: &str, pos: Pos, what: &str) -> Option<Rc<GroupFile>> {
        let shown = format!("./{real}");
        let bytes = match self.files.read(real) {
            Ok(Some(b)) => b,
            Ok(None) => {
                self.diags
                    .add(pos, format!("{what}: from: {shown} doesn't exist"));
                return None;
            }
            Err(e) => {
                self.diags
                    .add(pos, format!("{what}: from: can't read {shown}: {e}"));
                return None;
            }
        };
        if bytes.len() > MAX_GROUP_FILE_BYTES {
            self.diags.add(
                pos,
                format!("{what}: from: {shown} is larger than {MAX_GROUP_FILE_BYTES} bytes"),
            );
            return None;
        }
        let Ok(src) = String::from_utf8(bytes) else {
            self.diags
                .add(pos, format!("{what}: from: {shown} isn't UTF-8"));
            return None;
        };
        let jobs = self.in_file(real, src.clone(), |c| {
            let root = match yaml::parse(&c.src) {
                Ok(root) => root,
                Err(e) => {
                    c.diags.add(e.pos, format!("invalid YAML: {}", e.message));
                    return None;
                }
            };
            let entries = c.mapping(&root, "group file");
            for e in &entries {
                if GROUP_FILE_KEYS.contains(&e.key.as_str()) {
                    continue;
                }
                c.diags.add(
                    e.key_pos,
                    format!(
                        "group file: unknown key {:?}; a group file has only jobs:, and {:?} is set in .hod/pipeline.yaml",
                        e.key, e.key
                    ),
                );
            }
            let Some(jobs) = entries.iter().find(|e| e.key == "jobs") else {
                c.diags
                    .add(root.pos, "group file: missing required key \"jobs\"");
                return None;
            };
            let mut out = Vec::new();
            for je in c.mapping(&jobs.value, "jobs") {
                if !is_job_name(&je.key) {
                    c.diags.add(
                        je.key_pos,
                        format!(
                            "jobs: {:?} is not a valid job name (letters, digits, _ and -)",
                            je.key
                        ),
                    );
                    continue;
                }
                out.push(je);
            }
            Some(out)
        })?;
        Some(Rc::new(GroupFile {
            path: real.to_string(),
            src,
            jobs,
        }))
    }

    /// The jobs a pipeline job with `from:` makes.
    pub(super) fn group_call(&mut self, e: &Entry) -> Vec<ir::Job> {
        let what = format!("job {}", e.key);
        let entries = self.mapping(&e.value, &what);
        let Some(group) = self.groups.get(&e.key).cloned() else {
            return Vec::new();
        };
        let files = group
            .files
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        for f in &entries {
            let key = f.key.as_str();
            if GROUP_KEYS.contains(&key) || key == "uses" {
                // uses: with from: is reported when the group is read.
                continue;
            }
            if JOB_KEYS.contains(&key) || JOB_FUTURE.contains(&key) || CALLER_KEYS.contains(&key) {
                let place = if files.is_empty() {
                    "on the jobs in its files".to_string()
                } else {
                    format!("on the jobs in {files}")
                };
                self.diags.add(
                    f.key_pos,
                    format!(
                        "{what}: a group's jobs are set in its files: put {key} {place}; next to from: a job sets only {}",
                        GROUP_KEYS[1..].join(", ")
                    ),
                );
            } else {
                let hint = did_you_mean(key, GROUP_KEYS);
                self.diags
                    .add(f.key_pos, format!("{what}: unknown key {key:?}{hint}"));
            }
        }
        if group.jobs.is_empty() {
            return Vec::new();
        }
        let siblings = group.siblings();
        let (needs, matrix, caller_if) = self.caller_parts(&entries, &siblings, e, &what);

        let old = self.siblings.replace(Rc::new(siblings.clone()));
        let mut out = Vec::new();
        for (index, j, full) in &group.jobs {
            let (shown, file) = &group.files[*index];
            let caller = Caller {
                name: full.clone(),
                origin: ir::JobTemplate {
                    key: e.key.clone(),
                    job: j.key.clone(),
                    origin: shown.clone(),
                    ..Default::default()
                },
                siblings: &siblings,
                caller_needs: &needs,
                caller_matrix: matrix.as_ref(),
                caller_if: caller_if.as_ref(),
                file: &file.path,
                via: Via::Group,
            };
            let jobs = self.in_file(&file.path, file.src.clone(), |c| {
                c.job_with(j, Some(&caller))
            });
            out.extend(jobs);
        }
        self.siblings = old;
        out
    }

    /// A template's or group's call: its own `needs:`, `matrix:` and
    /// `if:`, checked in that order, for the jobs it makes.
    pub(super) fn caller_parts(
        &mut self,
        entries: &[Entry],
        siblings: &HashMap<String, String>,
        e: &Entry,
        what: &str,
    ) -> (Vec<String>, Option<Matrix>, Option<ir::Expr>) {
        let get = |k: &str| entries.iter().find(|f| f.key == k);
        let needs = match get("needs") {
            Some(f) => {
                let list = self.string_list(&f.value, &format!("{what}: needs"));
                let list = self.check_caller_needs(list, siblings, &e.key, what, f.value.pos);
                self.expand_needs(list)
            }
            None => Vec::new(),
        };
        let matrix = get("matrix").map(|f| self.matrix(&f.value, &e.key));
        let keys = matrix.as_ref().map(|m| &m.keys);
        let scope = super::Scope::Job(&needs, keys, None);
        let caller_if =
            get("if").and_then(|f| self.expr(&f.value, format!("{what}: if"), Want::Bool, scope));
        (needs, matrix, caller_if)
    }

    /// Reports a caller's `needs:` that its own jobs' short names would
    /// hide: inside, `jobs.<name>` means the sibling. Returns `needs`
    /// without the caller itself, reported here once rather than again for
    /// each of its jobs.
    pub(super) fn check_caller_needs(
        &mut self,
        mut needs: Vec<String>,
        siblings: &HashMap<String, String>,
        key: &str,
        what: &str,
        pos: Pos,
    ) -> Vec<String> {
        if needs.iter().any(|n| n == key) {
            self.diags.add(pos, format!("{what}: needs itself"));
            needs.retain(|n| n != key);
        }
        for n in &needs {
            if let Some(full) = siblings.get(n) {
                self.diags.add(
                    pos,
                    format!(
                        "{what}: needs {n:?}, but its own job {full} is also called {n:?} inside, where jobs.{n} would mean that one; rename one of them"
                    ),
                );
            }
        }
        needs
    }
}
