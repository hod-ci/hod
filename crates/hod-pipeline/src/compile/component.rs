//! Step components (`uses:`, design/components.md): the files the
//! compiler reads them from, their `component.yaml`, and what a `uses:` step
//! passes them (`with:`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use buffa::MessageField;
use hod_proto::hod::v1 as ir;

use super::names::{closest, is_ident};
use super::steps::output_name_problem;
use super::{Compiler, Entry, Scope, Want};
use crate::diag::Pos;
use crate::files::FileKind;
use crate::yaml::{self, Kind, Node, Scalar};

/// The directories of the local components `src` uses (`uses: ./<dir>`),
/// relative to the repository root, for fetching their files before
/// compiling. Lenient: anything it can't read is left to the compiler.
pub fn component_refs(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in uses_values(src) {
        if let Ok(dir) = local_dir(&u)
            && !out.contains(&dir)
        {
            out.push(dir);
        }
    }
    out
}

/// The published components `src` uses (`uses: hod/setup-go@v1`), as
/// written, in order and without repeats: what `hod.lock` must hold.
pub fn published_refs(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in uses_values(src) {
        if !u.starts_with("./") && u.contains('@') && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// The group files `src` takes jobs from (`from:`), normalised and
/// relative to the repository root (`.hod/jobs/test.yaml`), in order and
/// without repeats, for fetching them before compiling. Lenient: paths the
/// compiler would reject are left out.
pub fn group_refs(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(root) = yaml::parse(src) else {
        return out;
    };
    let Some(Node {
        kind: Kind::Map(jobs),
        ..
    }) = field(&root, "jobs")
    else {
        return out;
    };
    for (_, job) in &jobs {
        let paths: Vec<Node> = match field(job, "from") {
            Some(Node {
                kind: Kind::Seq(items),
                ..
            }) => items,
            Some(n) => vec![n],
            None => Vec::new(),
        };
        for p in &paths {
            if let Kind::Scalar(s) = &p.kind
                && let Ok(path) = super::group::group_path(&s.value)
                && !out.contains(&path)
            {
                out.push(path);
            }
        }
    }
    out
}

/// A file's text, with links followed inside the repository; `None` if it
/// isn't there or can't be read.
fn read_resolved(files: &dyn crate::files::Files, path: &str) -> Option<String> {
    let (real, kind) = crate::files::resolve(files, path).ok()??;
    if !matches!(kind, FileKind::File | FileKind::Executable) {
        return None;
    }
    let bytes = files.read(&real).ok()??;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The published components `src` uses, those its group files use, and
/// those the local templates they use name in their own steps (all read
/// from `files`, following links), in order and without repeats. A
/// published template's own components come from its `component.yaml` once
/// it is fetched: [`published_refs`] of that.
pub fn published_refs_with(src: &str, files: &dyn crate::files::Files) -> Vec<String> {
    let mut texts = vec![src.to_string()];
    texts.extend(
        group_refs(src)
            .iter()
            .filter_map(|p| read_resolved(files, p)),
    );
    let mut out: Vec<String> = Vec::new();
    let mut add = |refs: Vec<String>| {
        for r in refs {
            if !out.contains(&r) {
                out.push(r);
            }
        }
    };
    for text in &texts {
        add(published_refs(text));
    }
    for text in &texts {
        for dir in component_refs(text) {
            if let Some(manifest) = read_resolved(files, &format!("{dir}/component.yaml")) {
                add(published_refs(&manifest));
            }
        }
    }
    out
}

/// The node of `key` in the mapping `n`, if it has one.
fn field(n: &Node, key: &str) -> Option<Node> {
    let Kind::Map(pairs) = &n.kind else {
        return None;
    };
    pairs.iter().find_map(|(k, v)| match &k.kind {
        Kind::Scalar(s) if s.value == key => Some(v.clone()),
        _ => None,
    })
}

/// Every job's, guard's and step's `uses:` value. A template's
/// `component.yaml` and a group file have `jobs:` too, so this reads the
/// components they use as well.
fn uses_values(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(root) = yaml::parse(src) else {
        return out;
    };
    let Some(Node {
        kind: Kind::Map(jobs),
        ..
    }) = field(&root, "jobs")
    else {
        return out;
    };
    for (_, job) in &jobs {
        if let Some(Node {
            kind: Kind::Scalar(s),
            ..
        }) = field(job, "uses")
        {
            out.push(s.value.clone());
        }
        if let Some(Node {
            kind: Kind::Seq(guards),
            ..
        }) = field(job, "guards")
        {
            for guard in &guards {
                if let Some(Node {
                    kind: Kind::Scalar(s),
                    ..
                }) = field(guard, "uses")
                {
                    out.push(s.value.clone());
                }
            }
        }
        let Some(Node {
            kind: Kind::Seq(steps),
            ..
        }) = field(job, "steps")
        else {
            continue;
        };
        for step in &steps {
            if let Some(Node {
                kind: Kind::Scalar(s),
                ..
            }) = field(step, "uses")
            {
                out.push(s.value.clone());
            }
        }
    }
    out
}

/// The repository directory of a local component (`./<dir>`), normalized.
fn local_dir(uses: &str) -> Result<String, String> {
    let Some(rest) = uses.strip_prefix("./") else {
        return Err(format!(
            "{uses:?}: a component is a path in the repository starting with ./, such as ./.hod/components/<name>, or a published one with its version, such as hod/setup-go@v1"
        ));
    };
    let mut parts = Vec::new();
    for seg in rest.trim_end_matches('/').split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "{uses:?}: a component's path can't leave the repository or use \"..\""
                ));
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(format!("{uses:?}: name the component's directory"));
    }
    Ok(parts.join("/"))
}

/// Why a component can't export the variable `name`, if it can't: names
/// Hod sets, PATH (exported with `path: true`), and variables that make
/// programs load or run other code, such as `LD_PRELOAD` or `BASH_ENV`, which
/// would let a component take over every later step (GitHub only refuses
/// `NODE_OPTIONS`; `LD_PRELOAD` through `GITHUB_ENV` still works there).
pub fn export_problem(name: &str) -> Option<String> {
    const HOOKS: &[&str] = &[
        "BASH_ENV",
        "ENV",
        "ZDOTDIR",
        "PROMPT_COMMAND",
        "SHELLOPTS",
        "BASHOPTS",
        "IFS",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONSTARTUP",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONINSPECT",
        "PERL5OPT",
        "PERL5LIB",
        "PERLLIB",
        "RUBYOPT",
        "RUBYLIB",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_EXEC_PATH",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_TEMPLATE_DIR",
        "LUA_INIT",
        "PHPRC",
        // Where tools find their configuration, which can name programs to
        // run (core.sshCommand, credential helpers, exec plugins).
        "HOME",
        "XDG_CONFIG_HOME",
        "KUBECONFIG",
        "DOCKER_CONFIG",
        "CARGO_HOME",
        // Programs that tools run, or flags that name one.
        "GIT_PROXY_COMMAND",
        "GIT_EXTERNAL_DIFF",
        "GIT_PAGER",
        "GIT_EDITOR",
        "GIT_SEQUENCE_EDITOR",
        "PAGER",
        "EDITOR",
        "VISUAL",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "GOFLAGS",
        // Which certificates to trust.
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "GIT_SSL_CAINFO",
        "GIT_SSL_CAPATH",
    ];
    if !is_ident(name) {
        return Some(format!("{name:?} is not a valid variable name"));
    }
    if name == "PATH" {
        return Some("PATH: export directories with `path: true` instead".into());
    }
    if name.starts_with("HOD_") || name.starts_with("GIT_CONFIG") {
        return Some(format!("{name}: Hod sets this"));
    }
    if crate::BUILTIN_ENV.contains(&name) {
        return Some(format!("{name}: Hod sets this for every step"));
    }
    if HOOKS.contains(&name)
        || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("LUA_INIT")
        // npm_config_node_options and the like: npm reads every one.
        || name.to_ascii_lowercase().starts_with("npm_config_")
    {
        return Some(format!(
            "{name} can make programs load or run other code, so a component could take over every later step; set it in the step's own env: instead"
        ));
    }
    None
}

/// A component's input, as its `component.yaml` declares it.
pub(super) struct Input {
    pub name: String,
    pub ty: String,
    /// Its default, as a literal in the output file format; `None` means
    /// required.
    pub default: Option<String>,
    /// A `steps` input's default: the steps (a template's only).
    pub steps_default: Option<Vec<Node>>,
    /// `destination: true`: where the component sends what it's given.
    pub destination: bool,
}

/// A component read from its `component.yaml`.
pub(super) struct Manifest {
    /// Its IR, for every step that uses it.
    pub ir: ir::Component,
    pub inputs: Vec<Input>,
    /// The secrets and identities a step that uses it must be granted.
    pub secrets: Vec<String>,
    pub identities: Vec<String>,
    /// Set for a template (`jobs:`).
    pub template: Option<super::template::Def>,
}

const MANIFEST_KEYS: &[&str] = &[
    "name",
    "description",
    "runs",
    "image",
    "entrypoint",
    "shell",
    "user",
    "inputs",
    "outputs",
    "exports",
    "needs",
    "requires",
    "cache",
    "post",
    "examples",
    "lifetime",
    "jobs",
    "secrets",
];

/// The keys a template's `component.yaml` takes; the others are a step
/// component's.
const TEMPLATE_KEYS: &[&str] = &["name", "description", "inputs", "secrets", "jobs"];

/// How long a `post:` may run by default.
const POST_TIMEOUT_MS: u64 = 5 * 60 * 1000;

impl Compiler<'_> {
    /// Runs `f` with `src` as the file being compiled, so positions and
    /// messages refer to `path`.
    pub(super) fn in_file<T>(
        &mut self,
        path: &str,
        src: String,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.with_src(Some(path.to_string()), src, f)
    }

    /// Like [`Self::in_file`]; `None` is the pipeline file.
    pub(super) fn with_src<T>(
        &mut self,
        path: Option<String>,
        src: String,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let old_src = std::mem::replace(&mut self.src, Cow::Owned(src));
        let old_path = std::mem::replace(&mut self.diags.current, path);
        let out = f(self);
        self.src = old_src;
        self.diags.current = old_path;
        out
    }

    /// The component a `uses:` names, read once per pipeline; `None` after
    /// reporting why it can't be used.
    pub(super) fn component(&mut self, uses: &Node, what: &str) -> Option<Rc<Manifest>> {
        let text = self.scalar(uses, &format!("{what}: uses"))?;
        if !text.starts_with("./") && text.contains('@') {
            return self.published_component(uses, &text, what);
        }
        if let Some(t) = &self.tmpl
            && t.published
            && !t.in_caller_steps.get()
        {
            self.diags.add(
                uses.pos,
                format!(
                    "{what}: uses: {text}: a published template's steps can't use ./ components, which would be paths in the caller's repository; publish it as a component of its own"
                ),
            );
            return None;
        }
        let dir = match local_dir(&text) {
            Ok(d) => d,
            Err(e) => {
                self.diags.add(uses.pos, format!("{what}: uses: {e}"));
                return None;
            }
        };
        let origin = format!("./{dir}");
        if let Some(m) = self.components.get(&origin) {
            if m.is_none() {
                self.diags.add(
                    uses.pos,
                    format!("{what}: uses: {origin} has problems, reported in its component.yaml"),
                );
            }
            return m.clone();
        }
        let path = format!("{dir}/component.yaml");
        // The directory, or component.yaml, may be a link inside the
        // repository.
        let src = match crate::files::resolve(self.files, &dir) {
            Err(e) => Err(e),
            Ok(Some((real, FileKind::Dir))) => {
                match crate::files::resolve(self.files, &format!("{real}/component.yaml")) {
                    Err(e) => Err(e),
                    Ok(Some((file, FileKind::File | FileKind::Executable))) => {
                        match self.files.read(&file) {
                            Ok(Some(b)) => {
                                String::from_utf8(b).map_err(|_| format!("{path} isn't UTF-8"))
                            }
                            Ok(None) => Err(format!("{origin} has no component.yaml")),
                            Err(e) => Err(format!("reading {path}: {e}")),
                        }
                    }
                    _ => Err(format!("{origin} has no component.yaml")),
                }
                .map(|src| (src, real))
            }
            _ => Err(format!("there is no component at {origin}")),
        };
        let (src, dir) = match src {
            Ok(s) => s,
            Err(e) => {
                self.diags.add(uses.pos, format!("{what}: uses: {e}"));
                self.components.insert(origin, None);
                return None;
            }
        };
        let before = self.diags.items.len();
        let manifest = self.in_file(&path, src, |c| c.manifest(&origin, &dir));
        let manifest = manifest
            .filter(|_| self.diags.items.len() == before)
            .map(Rc::new);
        if manifest.is_none() {
            self.diags.add(
                uses.pos,
                format!("{what}: uses: {origin} has problems, reported in its component.yaml"),
            );
        }
        self.components.insert(origin, manifest.clone());
        manifest
    }

    /// `hod.lock`, read once; `None` after reporting why it can't be used.
    fn lock(&mut self, uses: &Node, what: &str, text: &str) -> Option<Rc<crate::lock::Lock>> {
        if let Some(l) = &self.lock {
            return l.clone();
        }
        let lock = match self.files.read(crate::lock::FILE) {
            Ok(Some(bytes)) => match String::from_utf8(bytes) {
                Ok(src) => match crate::lock::Lock::parse(&src) {
                    Ok(l) => Some(Rc::new(l)),
                    Err(e) => {
                        self.in_file(crate::lock::FILE, src, |c| c.diags.add(e.pos, e.message));
                        None
                    }
                },
                Err(_) => {
                    self.diags.add(
                        uses.pos,
                        format!("{what}: uses: {} isn't UTF-8", crate::lock::FILE),
                    );
                    None
                }
            },
            Ok(None) => {
                self.diags.add(
                    uses.pos,
                    format!("{what}: uses: {text} isn't locked: there is no {}; run hod component update", crate::lock::FILE),
                );
                None
            }
            Err(e) => {
                self.diags.add(
                    uses.pos,
                    format!("{what}: uses: reading {}: {e}", crate::lock::FILE),
                );
                None
            }
        };
        self.lock = Some(lock.clone());
        lock
    }

    /// A published component (`hod/setup-go@v1`): its entry in
    /// `hod.lock`, and its files, fetched by digest before compiling.
    fn published_component(&mut self, uses: &Node, text: &str, what: &str) -> Option<Rc<Manifest>> {
        if let Some(m) = self.components.get(text) {
            return m.clone();
        }
        let manifest = self.read_published(uses, text, what).map(Rc::new);
        self.components.insert(text.to_owned(), manifest.clone());
        manifest
    }

    fn read_published(&mut self, uses: &Node, text: &str, what: &str) -> Option<Manifest> {
        let lock = self.lock(uses, what, text)?;
        let Some(entry) = lock.components.get(text) else {
            self.diags.add(
                uses.pos,
                format!(
                    "{what}: uses: {text} isn't in {}; run hod component update",
                    crate::lock::FILE
                ),
            );
            return None;
        };
        let published = self.published.filter(|p| p.has(&entry.digest));
        let Some(published) = published else {
            self.diags.add(
                uses.pos,
                format!(
                    "{what}: uses: the files of {text} ({}) weren't fetched",
                    entry.digest
                ),
            );
            return None;
        };
        let dir = crate::files::Published::dir(&entry.digest);
        let src =
            match crate::files::Files::read(&published.files, &format!("{dir}/component.yaml")) {
                Ok(Some(b)) => String::from_utf8(b).ok(),
                _ => None,
            };
        let Some(src) = src else {
            self.diags.add(
                uses.pos,
                format!("{what}: uses: {text} has no component.yaml"),
            );
            return None;
        };
        let repo_files = std::mem::replace(&mut self.files, &published.files);
        let before = self.diags.items.len();
        let shown = format!("{text} (component.yaml)");
        let manifest = self.in_file(&shown, src, |c| {
            let mut m = c.manifest(text, &dir)?;
            if m.ir.runs.as_known() == Some(ir::ComponentRuns::COMPONENT_RUNS_CONTAINER)
                && !m.ir.image.contains("@sha256:")
            {
                c.diags.add(
                    Pos { line: 1, column: 1 },
                    format!(
                        "image {:?} isn't pinned to a digest; hod component publish pins it",
                        m.ir.image
                    ),
                );
            }
            m.ir.published = MessageField::some(ir::PublishedComponent {
                repository: entry.repository.clone(),
                version: entry.version.clone(),
                digest: entry.digest.clone(),
                signer: entry.signer.clone(),
                ..Default::default()
            });
            Some(m)
        });
        self.files = repo_files;
        let manifest = manifest.filter(|_| self.diags.items.len() == before);
        if manifest.is_none() {
            self.diags.add(
                uses.pos,
                format!("{what}: uses: {text} has problems, reported in its component.yaml"),
            );
        }
        manifest
    }

    /// Reads the `component.yaml` being compiled.
    fn manifest(&mut self, origin: &str, dir: &str) -> Option<Manifest> {
        let root = match yaml::parse(&self.src) {
            Ok(root) => root,
            Err(e) => {
                self.diags
                    .add(e.pos, format!("invalid YAML: {}", e.message));
                return None;
            }
        };
        let what = "component";
        self.check_links(dir, root.pos);
        let entries = self.mapping(&root, what);
        self.check_keys(&entries, MANIFEST_KEYS, &[], what);
        if entries.iter().any(|e| e.key == "jobs") {
            return self.template_manifest(origin, &root, &entries);
        }
        if let Some(e) = entries.iter().find(|e| e.key == "secrets") {
            self.diags.add(
                e.key_pos,
                "secrets: is for templates (a component.yaml with jobs:); a step component lists the secrets its step must be granted in needs: secrets",
            );
        }
        let get = |k: &str| entries.iter().find(|e| e.key == k);
        let mut c = ir::Component {
            origin: origin.to_string(),
            runs: ir::ComponentRuns::COMPONENT_RUNS_CONTAINER.into(),
            ..Default::default()
        };
        match get("name") {
            Some(e) => c.name = self.scalar(&e.value, "name").unwrap_or_default(),
            None => self
                .diags
                .add(root.pos, "component: missing required key \"name\""),
        }
        if let Some(e) = get("description") {
            self.scalar(&e.value, "description");
        }
        let job = match get("runs") {
            None => false,
            Some(e) => match self.scalar(&e.value, "runs").as_deref() {
                Some("container") => false,
                Some("job") => true,
                Some(other) => {
                    self.diags.add(
                        e.value.pos,
                        format!("runs: {other:?}: a component runs as \"container\" (in a container of its own, the default) or \"job\" (inside the job)"),
                    );
                    false
                }
                None => false,
            },
        };
        if job {
            c.runs = ir::ComponentRuns::COMPONENT_RUNS_JOB.into();
        }
        match (get("image"), job) {
            (Some(e), true) => self.diags.add(
                e.key_pos,
                "image: a runs: job component runs in the job's own image; image: is for runs: container",
            ),
            (Some(e), false) => c.image = self.scalar(&e.value, "image").unwrap_or_default(),
            (None, false) => self.diags.add(
                root.pos,
                "component: a runs: container component needs image:, a prebuilt image that has sh",
            ),
            (None, true) => {}
        }
        if let Some(e) = get("shell") {
            let shell = self.scalar(&e.value, "shell").unwrap_or_default();
            if shell.is_empty() || shell.contains(char::is_whitespace) || shell.contains('/') {
                self.diags.add(
                    e.value.pos,
                    format!("shell: {shell:?}: name a shell the image has, such as sh or bash"),
                );
            }
            c.shell = shell;
        }
        match get("entrypoint") {
            Some(e) => {
                c.entrypoint = self.entrypoint(&e.value, "entrypoint", dir, job, &c.shell);
            }
            None => self
                .diags
                .add(root.pos, "component: missing required key \"entrypoint\""),
        }
        if let Some(e) = get("user") {
            match self.scalar(&e.value, "user").as_deref() {
                Some("root") if !job => c.user = "root".into(),
                Some("root") => self.diags.add(
                    e.key_pos,
                    "user: a runs: job component runs as the job's steps do",
                ),
                Some(other) => self.diags.add(
                    e.value.pos,
                    format!("user: {other:?}: the only choice is root; by default a component runs as the job's step user"),
                ),
                None => {}
            }
        }
        let mut inputs = Vec::new();
        if let Some(e) = get("inputs") {
            inputs = self.inputs(&e.value, false);
        }
        c.inputs = inputs
            .iter()
            .map(|i| ir::StepOutput {
                name: i.name.clone(),
                r#type: i.ty.clone(),
                ..Default::default()
            })
            .collect();
        c.destinations = inputs
            .iter()
            .filter(|i| i.destination)
            .map(|i| ir::Destination {
                name: i.name.clone(),
                default: i.default.clone(),
                ..Default::default()
            })
            .collect();
        if let Some(e) = get("outputs") {
            c.outputs = self.step_outputs(&e.value, what);
        }
        let (mut secrets, mut identities) = (Vec::new(), Vec::new());
        if let Some(e) = get("lifetime") {
            match self.scalar(&e.value, "lifetime").as_deref() {
                Some("job") if !job => c.lifetime = "job".into(),
                Some("job") => self.diags.add(
                    e.key_pos,
                    "lifetime: job is for guards, which run in a container of their own: runs: container",
                ),
                Some(other) => self.diags.add(
                    e.value.pos,
                    format!("lifetime: {other:?}: the only choice is job, for a guard that runs for the whole job; a step component runs for its step"),
                ),
                None => {}
            }
        }
        if let Some(e) = get("needs") {
            let needs = self.mapping(&e.value, "needs");
            self.check_keys(
                &needs,
                &["secrets", "identity", "network", "gateway"],
                &[],
                "needs",
            );
            for n in &needs {
                if n.key == "gateway" {
                    c.gateway = self.boolean(&n.value, "needs: gateway").unwrap_or_default();
                    if c.gateway && c.lifetime != "job" {
                        self.diags.add(
                            n.key_pos,
                            "needs: gateway: only a guard (lifetime: job) can be the job's gateway",
                        );
                    }
                    continue;
                }
                let list = self.string_list(&n.value, &format!("needs: {}", n.key));
                match n.key.as_str() {
                    "secrets" => secrets = list,
                    "identity" => identities = list,
                    _ => {
                        for host in list {
                            let Some(name) = host.strip_prefix("inputs.") else {
                                c.network.push(host);
                                continue;
                            };
                            match inputs.iter().find(|i| i.name == name) {
                                Some(i) if i.ty == "string" => {
                                    c.network_inputs.push(name.to_string());
                                }
                                Some(i) => self.diags.add(
                                    n.value.pos,
                                    format!("needs: network: {host}: input {name} is a {}; a host comes from a string input", i.ty),
                                ),
                                None => {
                                    let names: Vec<&str> =
                                        inputs.iter().map(|i| i.name.as_str()).collect();
                                    let hint = closest(name, &names)
                                        .map(|s| format!(" (did you mean \"inputs.{s}\"?)"))
                                        .unwrap_or_default();
                                    self.diags.add(
                                        n.value.pos,
                                        format!("needs: network: {host}: the component has no input {name:?}{hint}"),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        if c.lifetime == "job" {
            for k in ["outputs", "exports", "post", "cache"] {
                if let Some(e) = get(k) {
                    self.diags.add(
                        e.key_pos,
                        format!(
                            "{k}: a guard (lifetime: job) runs beside the steps, so it has no {k}"
                        ),
                    );
                }
            }
            if !secrets.is_empty() || !identities.is_empty() {
                self.diags.add(
                    root.pos,
                    "needs: a guard (lifetime: job) can't be granted secrets or identity",
                );
            }
        }
        if let Some(e) = get("exports") {
            if job {
                c.exports = MessageField::some(self.exports(&e.value, &secrets));
            } else {
                // Its own files go away with its container, so a PATH or
                // variable it exported could only point later steps at
                // the workspace: the job's power without the runs: job
                // policy entry. Values reach the steps that ask for them,
                // as outputs.
                self.diags.add(
                    e.key_pos,
                    "exports: a runs: container component can't change later steps' environment; declare an output and map it in the steps that want it, such as env: { X: ${{ steps.<id>.outputs.x }} }",
                );
            }
        }
        if let Some(e) = get("requires") {
            c.requires = self.string_list(&e.value, "requires");
            for r in &c.requires {
                if r.is_empty() || r.contains(char::is_whitespace) || r.contains('/') {
                    self.diags.add(
                        e.value.pos,
                        format!("requires: {r:?}: name a command, such as tar"),
                    );
                }
            }
        }
        if let Some(e) = get("cache") {
            let never = matches!(&e.value.kind, Kind::Scalar(s) if s.value == "never");
            if !never {
                let entries = self.mapping(&e.value, "cache");
                self.check_keys(&entries, &["inputs"], &[], "cache");
                let mut cache = ir::StepCache::default();
                for x in &entries {
                    cache.inputs = self.string_list(&x.value, "cache: inputs");
                }
                if cache.inputs.is_empty() {
                    self.diags.add(
                        e.value.pos,
                        "cache needs at least one entry in inputs, or is never",
                    );
                }
                if !secrets.is_empty() || !identities.is_empty() {
                    self.diags.add(
                        e.key_pos,
                        "cache: a component that needs secrets or identity is never cached",
                    );
                }
                c.cache = MessageField::some(cache);
            }
        }
        if let Some(e) = get("post") {
            let entries = self.mapping(&e.value, "post");
            self.check_keys(&entries, &["entrypoint", "timeout"], &[], "post");
            let mut post = ir::ComponentPost {
                timeout_ms: POST_TIMEOUT_MS,
                ..Default::default()
            };
            let mut have = false;
            for x in &entries {
                if x.key == "entrypoint" {
                    have = true;
                    post.entrypoint =
                        self.entrypoint(&x.value, "post: entrypoint", dir, job, &c.shell);
                } else if let Some(ms) = self.duration(&x.value, "post: timeout") {
                    post.timeout_ms = ms;
                }
            }
            if !have {
                self.diags
                    .add(e.value.pos, "post: missing required key \"entrypoint\"");
            }
            c.post = MessageField::some(post);
        }
        if let Some(e) = get("examples")
            && !matches!(e.value.kind, Kind::Seq(_))
        {
            self.diags.add(
                e.value.pos,
                "examples must be a list, run by `hod component test`",
            );
        }
        Some(Manifest {
            ir: c,
            inputs,
            secrets,
            identities,
            template: None,
        })
    }

    /// A template's `component.yaml`: `name`, `inputs` (which may be
    /// `steps`), the names its grants use (`secrets`), and its `jobs`,
    /// compiled for each pipeline job that uses it.
    fn template_manifest(
        &mut self,
        origin: &str,
        root: &Node,
        entries: &[Entry],
    ) -> Option<Manifest> {
        let mut c = ir::Component {
            origin: origin.to_string(),
            ..Default::default()
        };
        for e in entries {
            if !TEMPLATE_KEYS.contains(&e.key.as_str()) {
                self.diags.add(
                    e.key_pos,
                    format!(
                        "component: {} is for step components; a template (a component.yaml with jobs:) takes {}",
                        e.key,
                        TEMPLATE_KEYS.join(", ")
                    ),
                );
            }
        }
        let get = |k: &str| entries.iter().find(|e| e.key == k);
        match get("name") {
            Some(e) => c.name = self.scalar(&e.value, "name").unwrap_or_default(),
            None => self
                .diags
                .add(root.pos, "component: missing required key \"name\""),
        }
        if let Some(e) = get("description") {
            self.scalar(&e.value, "description");
        }
        let inputs = get("inputs")
            .map(|e| self.inputs(&e.value, true))
            .unwrap_or_default();
        c.inputs = inputs
            .iter()
            .filter(|i| i.ty != "steps")
            .map(|i| ir::StepOutput {
                name: i.name.clone(),
                r#type: i.ty.clone(),
                ..Default::default()
            })
            .collect();
        let mut secrets: Vec<String> = Vec::new();
        if let Some(e) = get("secrets") {
            for name in self.string_list(&e.value, "secrets") {
                if !super::names::is_ident(&name) {
                    self.diags.add(
                        e.value.pos,
                        format!(
                            "secrets: {name:?} is not a valid secret name (letters, digits, _)"
                        ),
                    );
                } else if secrets.contains(&name) {
                    self.diags
                        .add(e.value.pos, format!("secrets: {name} is listed twice"));
                } else {
                    secrets.push(name);
                }
            }
        }
        let jobs_entry = get("jobs").expect("a template has jobs:");
        let jobs = self.mapping(&jobs_entry.value, "jobs");
        if jobs.is_empty() {
            self.diags.add(
                jobs_entry.key_pos,
                "jobs: a template makes at least one job",
            );
        }
        for j in &jobs {
            if !super::names::is_job_name(&j.key) {
                self.diags.add(
                    j.key_pos,
                    format!(
                        "jobs: {:?} is not a valid job name (letters, digits, _ and -)",
                        j.key
                    ),
                );
            }
        }
        Some(Manifest {
            ir: c,
            inputs,
            secrets: Vec::new(),
            identities: Vec::new(),
            template: Some(super::template::Def {
                jobs,
                secrets,
                src: self.src.to_string(),
                path: self.diags.current.clone().unwrap_or_default(),
            }),
        })
    }

    /// An `entrypoint`: a path in the component's directory, or for
    /// `runs: container` an absolute path in its image.
    fn entrypoint(&mut self, n: &Node, what: &str, dir: &str, job: bool, shell: &str) -> String {
        let Some(e) = self.scalar(n, what) else {
            return String::new();
        };
        if e.starts_with('/') {
            if job {
                self.diags.add(
                    n.pos,
                    format!("{what}: {e:?}: a runs: job component's entrypoint is a path in its own directory"),
                );
            }
            return e;
        }
        let rel = match local_dir(&format!("./{e}")) {
            Ok(r) => r,
            Err(_) => {
                self.diags.add(
                    n.pos,
                    format!("{what}: {e:?}: a path in the component's directory, with no \"..\""),
                );
                return e;
            }
        };
        match crate::files::resolve(self.files, &format!("{dir}/{rel}")).map(|r| r.map(|(_, k)| k)) {
            Err(e) => self.diags.add(n.pos, format!("{what}: {e}")),
            Ok(None) => self.diags.add(
                n.pos,
                format!("{what}: {rel} doesn't exist in the component's directory"),
            ),
            Ok(Some(FileKind::Dir)) => {
                self.diags
                    .add(n.pos, format!("{what}: {rel} is a directory"))
            }
            Ok(Some(FileKind::File)) if shell.is_empty() => self.diags.add(
                n.pos,
                format!("{what}: {rel} isn't executable: make it executable (git update-index --chmod=+x {dir}/{rel}), or set shell: to run it as a script"),
            ),
            Ok(Some(_)) => {}
        }
        rel
    }

    /// Reports the links under the component's directory that leave the
    /// repository, or point at nothing: the job couldn't follow them.
    fn check_links(&mut self, dir: &str, at: Pos) {
        for path in self.files.list(dir) {
            if self.files.kind(&path) != Some(FileKind::Link) {
                continue;
            }
            let target = self.files.link(&path).unwrap_or_default();
            match crate::files::resolve(self.files, &path) {
                Err(e) => self.diags.add(at, format!("component: {e}")),
                Ok(None) => self.diags.add(
                    at,
                    format!("component: {path} -> {target}: the link points at nothing"),
                ),
                Ok(Some(_)) => {}
            }
        }
    }

    /// `inputs:`: names to a type, or to `{type, default, description}`.
    /// A template's inputs may also be `steps`.
    fn inputs(&mut self, n: &Node, template: bool) -> Vec<Input> {
        let mut out: Vec<Input> = Vec::new();
        let mut env: HashMap<String, String> = HashMap::new();
        for e in self.mapping(n, "inputs") {
            let what = format!("inputs: {}", e.key);
            if let Some(problem) = output_name_problem(&e.key) {
                self.diags.add(
                    e.key_pos,
                    format!("inputs: {}", problem.replace("output name", "input name")),
                );
                continue;
            }
            let upper = e.key.to_ascii_uppercase();
            if let Some(other) = env.insert(upper.clone(), e.key.clone()) {
                self.diags.add(
                    e.key_pos,
                    format!(
                        "{what}: inputs {other} and {} are both HOD_INPUT_{upper}",
                        e.key
                    ),
                );
            }
            let mut destination = false;
            let (ty_node, default) = match &e.value.kind {
                Kind::Map(_) => {
                    let fields = self.mapping(&e.value, &what);
                    self.check_keys(
                        &fields,
                        &["type", "default", "description", "destination"],
                        &[],
                        &what,
                    );
                    if let Some(f) = fields.iter().find(|f| f.key == "destination") {
                        destination = self
                            .boolean(&f.value, &format!("{what}: destination"))
                            .unwrap_or_default();
                    }
                    let ty = fields
                        .iter()
                        .find(|f| f.key == "type")
                        .map(|f| f.value.clone());
                    let default = fields
                        .iter()
                        .find(|f| f.key == "default")
                        .map(|f| f.value.clone());
                    if let Some(f) = fields.iter().find(|f| f.key == "description") {
                        self.scalar(&f.value, &format!("{what}: description"));
                    }
                    let Some(ty) = ty else {
                        self.diags.add(
                            e.value.pos,
                            format!("{what}: missing required key \"type\""),
                        );
                        continue;
                    };
                    (ty, default)
                }
                _ => (e.value.clone(), None),
            };
            let Some(ty) = self.scalar(&ty_node, &format!("{what}: type")) else {
                continue;
            };
            if ty == "steps" {
                if !template {
                    self.diags.add(
                        ty_node.pos,
                        format!("{what}: steps inputs are for templates (a component.yaml with jobs:); a step component's inputs are {}", super::OUTPUT_TYPES.join(", ")),
                    );
                    continue;
                }
                let steps_default = match default.as_ref().map(|d| &d.kind) {
                    None => None,
                    Some(Kind::Seq(items)) => Some(items.clone()),
                    Some(_) => {
                        self.diags.add(
                            default.as_ref().map_or(e.value.pos, |d| d.pos),
                            format!("{what}: default: a steps input's default is a list of steps, such as []"),
                        );
                        continue;
                    }
                };
                if destination {
                    self.diags.add(
                        e.key_pos,
                        format!("{what}: destination: only a string input can be a destination"),
                    );
                }
                out.push(Input {
                    name: e.key,
                    ty: "steps".into(),
                    default: None,
                    steps_default,
                    destination: false,
                });
                continue;
            }
            let Some(ty) = super::steps::output_type(&ty) else {
                self.diags.add(
                    ty_node.pos,
                    format!(
                        "{what}: unknown type {ty:?}; an input is one of {}{}",
                        super::OUTPUT_TYPES.join(", "),
                        if template { ", steps" } else { "" }
                    ),
                );
                continue;
            };
            let default = default.and_then(|d| self.literal(&d, ty, &format!("{what}: default")));
            if destination && (ty != "string" || template) {
                self.diags.add(
                    e.key_pos,
                    format!(
                        "{what}: destination: only a step component's string input can be a destination"
                    ),
                );
                destination = false;
            }
            out.push(Input {
                name: e.key,
                ty: ty.to_string(),
                default,
                steps_default: None,
                destination,
            });
        }
        out
    }

    /// A literal value of type `ty`, as it would be written to an output
    /// file: a scalar, or a YAML list of strings for `list(string)`.
    fn literal(&mut self, n: &Node, ty: &str, what: &str) -> Option<String> {
        let raw = match &n.kind {
            Kind::Seq(items) if ty == "list(string)" => {
                let items: Vec<String> = items
                    .iter()
                    .filter_map(|i| self.scalar(i, &format!("{what} item")))
                    .collect();
                serde_json::to_string(&items).ok()?
            }
            _ if ty == "string" && n.is_null() => String::new(),
            _ => self.scalar(n, what)?,
        };
        if let Err(e) = crate::outputs::parse(ty, raw.as_bytes()) {
            self.diags
                .add(n.pos, format!("{what}: {raw:?} isn't a {ty}: {e}"));
            return None;
        }
        Some(raw)
    }

    /// `exports:`.
    fn exports(&mut self, n: &Node, secrets: &[String]) -> ir::ComponentExports {
        let mut x = ir::ComponentExports::default();
        let entries = self.mapping(n, "exports");
        self.check_keys(&entries, &["path", "env", "files"], &[], "exports");
        for e in &entries {
            match e.key.as_str() {
                "path" => x.path = self.boolean(&e.value, "exports: path").unwrap_or_default(),
                "env" => {
                    for name in self.string_list(&e.value, "exports: env") {
                        match export_problem(&name) {
                            Some(p) => self.diags.add(e.value.pos, format!("exports: env: {p}")),
                            None if x.env.contains(&name) => self
                                .diags
                                .add(e.value.pos, format!("exports: env: {name} is listed twice")),
                            None => x.env.push(name),
                        }
                    }
                }
                _ => {
                    let Kind::Seq(items) = &e.value.kind else {
                        self.diags.add(
                            e.value.pos,
                            "exports: files must be a list of {name, path, secret}",
                        );
                        continue;
                    };
                    for item in items {
                        if let Some(f) = self.export_file(item, secrets, &x.files) {
                            x.files.push(f);
                        }
                    }
                }
            }
        }
        x
    }

    fn export_file(
        &mut self,
        n: &Node,
        secrets: &[String],
        seen: &[ir::ExportFile],
    ) -> Option<ir::ExportFile> {
        let what = "exports: files";
        let fields = self.mapping(n, what);
        self.check_keys(&fields, &["name", "path", "secret"], &[], what);
        let get = |k: &str| fields.iter().find(|f| f.key == k).map(|f| f.value.clone());
        let mut f = ir::ExportFile::default();
        for key in ["name", "path", "secret"] {
            let Some(v) = get(key) else {
                self.diags
                    .add(n.pos, format!("{what}: missing required key {key:?}"));
                return None;
            };
            let text = self.scalar(&v, &format!("{what}: {key}"))?;
            match key {
                "name" if !is_ident(&text) => self.diags.add(
                    v.pos,
                    format!(
                        "{what}: name {text:?}: letters, digits and _, not starting with a digit"
                    ),
                ),
                "name" if seen.iter().any(|s| s.name == text) => self
                    .diags
                    .add(v.pos, format!("{what}: name {text} is used twice")),
                "path" => {
                    let ok = text
                        .strip_prefix("~/")
                        .and_then(|r| local_dir(&format!("./{r}")).ok())
                        .is_some();
                    if !ok {
                        self.diags.add(
                            v.pos,
                            format!("{what}: path {text:?}: a path under the step's home, such as ~/.npmrc"),
                        );
                    }
                }
                "secret" if !secrets.contains(&text) => self.diags.add(
                    v.pos,
                    format!(
                        "{what}: secret {text} must be in needs: secrets, since the file holds it"
                    ),
                ),
                _ => {}
            }
            match key {
                "name" => f.name = text,
                "path" => f.path = text,
                _ => f.secret = text,
            }
        }
        Some(f)
    }

    /// A `uses:` step's `with:`: every input, defaults filled in, each
    /// checked against its type. `n` is `None` when the step has no `with:`.
    pub(super) fn with_inputs(
        &mut self,
        n: Option<&Node>,
        m: &Manifest,
        what: &str,
        at: Pos,
        scope: Scope<'_>,
    ) -> buffa::__private::HashMap<String, ir::Template> {
        let what = format!("{what}: with");
        let entries = n.map(|n| self.mapping(n, &what)).unwrap_or_default();
        self.unknown_inputs(&entries, m, &what);
        let mut out = buffa::__private::HashMap::default();
        for input in &m.inputs {
            let given = entries.iter().find(|e| e.key == input.name);
            let t = match (given, &input.default) {
                (Some(e), _) => self.input_value(&e.value, input, &what, scope),
                (None, Some(d)) => Some(literal_template(d)),
                (None, None) => {
                    self.diags.add(
                        n.map_or(at, |n| n.pos),
                        format!(
                            "{what}: missing input {:?} ({}), which {} requires",
                            input.name, input.ty, m.ir.origin
                        ),
                    );
                    None
                }
            };
            if let Some(t) = t {
                if m.ir.network_inputs.contains(&input.name)
                    && let Some(id) = reads_steps(&t)
                {
                    self.diags.add(
                        given.map_or(at, |e| e.value.pos),
                        format!(
                            "{what}: {}: steps.{id}: {} talks to this input's host, which the egress guard must know when the job starts, before any step runs",
                            input.name, m.ir.origin
                        ),
                    );
                }
                out.insert(input.name.clone(), t);
            }
        }
        out
    }

    /// Reports `with:` keys that name none of the component's inputs.
    pub(super) fn unknown_inputs(&mut self, entries: &[Entry], m: &Manifest, what: &str) {
        let names: Vec<&str> = m.inputs.iter().map(|i| i.name.as_str()).collect();
        for e in entries {
            if !names.contains(&e.key.as_str()) {
                let hint = closest(&e.key, &names)
                    .map(|s| format!(" (did you mean {s:?}?)"))
                    .unwrap_or_default();
                let has = if names.is_empty() {
                    "it takes none".to_string()
                } else {
                    format!("it takes {}", names.join(", "))
                };
                self.diags.add(
                    e.key_pos,
                    format!(
                        "{what}: {} has no input {:?}{hint}; {has}",
                        m.ir.origin, e.key
                    ),
                );
            }
        }
    }

    /// One input's value: a template for a string; for the other types a
    /// literal, or a single `${{ }}` of the input's type.
    pub(super) fn input_value(
        &mut self,
        n: &Node,
        input: &Input,
        what: &str,
        scope: Scope<'_>,
    ) -> Option<ir::Template> {
        let what = format!("{what}: {}", input.name);
        if input.ty == "string" {
            return self.template(n, what, scope);
        }
        if let Kind::Scalar(s) = &n.kind
            && let Some(inner) = single_expr(s, n.pos)
        {
            let x = self.expr(&inner, what.clone(), Want::Any, scope)?;
            if x.result_type != input.ty && x.result_type != "dyn" {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: the input is {}, but {:?} is {}",
                        input.ty, x.source, x.result_type
                    ),
                );
                return None;
            }
            return Some(ir::Template {
                parts: vec![ir::TemplatePart {
                    part: Some(ir::__buffa::oneof::template_part::Part::Expr(Box::new(x))),
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        if let Kind::Scalar(s) = &n.kind
            && s.value.contains("${{")
        {
            self.diags.add(
                n.pos,
                format!(
                    "{what}: a {} input takes a literal or one ${{{{ }}}} expression, not text around one",
                    input.ty
                ),
            );
            return None;
        }
        self.literal(n, &input.ty, &what)
            .map(|v| literal_template(&v))
    }
}

/// `${{ expr }}` and nothing else: the expression, as a node positioned
/// where it starts.
fn single_expr(s: &Scalar, pos: Pos) -> Option<Node> {
    let v = s.value.trim();
    let inner = v.strip_prefix("${{")?.strip_suffix("}}")?;
    if inner.contains("${{") || inner.contains("}}") {
        return None;
    }
    let lead = s.value.len() - s.value.trim_start().len() + 3;
    let trimmed = inner.trim_start();
    let at = s
        .verbatim_at
        .map(|b| b + lead + (inner.len() - trimmed.len()));
    Some(Node {
        kind: Kind::Scalar(Scalar {
            value: trimmed.trim_end().to_string(),
            style: yaml_rust2::scanner::TScalarStyle::Plain,
            verbatim_at: at,
        }),
        pos,
    })
}

/// The first earlier step a template reads (`steps.<id>`), if any.
pub(crate) fn reads_steps(t: &ir::Template) -> Option<String> {
    use ir::__buffa::oneof::template_part::Part;
    t.parts.iter().find_map(|p| match &p.part {
        Some(Part::Expr(x)) => hod_cel::references(&x.source)?.steps.into_iter().next(),
        _ => None,
    })
}

pub(super) fn literal_template(v: &str) -> ir::Template {
    ir::Template {
        parts: vec![ir::TemplatePart {
            part: Some(ir::__buffa::oneof::template_part::Part::Literal(
                v.to_string(),
            )),
            ..Default::default()
        }],
        ..Default::default()
    }
}

impl Compiler<'_> {
    /// Checks what a job's components export against each other and the
    /// job: one name comes from one place, so which value a step sees is
    /// never a question of order.
    pub(super) fn check_exports(&mut self, j: &ir::Job, what: &str, job_pos: Pos) {
        // (name, step index) of every export so far.
        let mut exported: Vec<(String, usize)> = Vec::new();
        for (i, step) in j.steps.iter().enumerate() {
            let pos = step.location.as_option().map_or(job_pos, |l| Pos {
                line: l.line,
                column: l.column,
            });
            let what = format!("{what}: step {}", i + 1);
            // A step's own env can't set what an earlier step exports.
            for (name, by) in &exported {
                if step.env.contains_key(name) {
                    self.diags.add(
                        pos,
                        format!("{what}: env: {name} is exported by step {}'s component; set it in one place", by + 1),
                    );
                }
                if let Some(g) = step.secrets.iter().find(|g| &g.env == name) {
                    self.diags.add(
                        pos,
                        format!("{what}: secret {} is mapped to {name}, which step {}'s component exports", g.name, by + 1),
                    );
                }
            }
            let Some(x) = step
                .component
                .as_option()
                .and_then(|c| c.exports.as_option())
            else {
                continue;
            };
            let names = x
                .env
                .iter()
                .cloned()
                .chain(x.path.then(|| "PATH".to_string()));
            for name in names {
                if let Some((_, by)) = exported.iter().find(|(n, _)| *n == name) {
                    self.diags.add(
                        pos,
                        format!("{what}: its component exports {name}, as step {}'s does; a name is exported by one component", by + 1),
                    );
                    continue;
                }
                if j.env.contains_key(&name) {
                    self.diags.add(
                        pos,
                        format!("{what}: its component exports {name}, which the job's env: sets; set it in one place"),
                    );
                }
                exported.push((name, i));
            }
        }
    }
}
