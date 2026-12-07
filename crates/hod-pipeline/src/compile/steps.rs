//! Steps: their keys, `cache:` and `outputs:`.

use buffa::MessageField;
use hod_proto::hod::v1 as ir;

use super::names::{did_you_mean, first_line, is_ident};
use super::{
    CEL_RESERVED, Compiler, OUTPUT_TYPES, STEP_FUTURE, STEP_KEYS, Scope, Want, loc, pos_of,
};
use crate::diag::Pos;
use crate::presets;
use crate::yaml::{Kind, Node};

/// A step's grants (`own`) after the job's: the job's first, but those
/// the step grants itself under the same name, then the step's own.
fn with_job_grants<T: Clone>(job: &[T], own: &mut Vec<T>, name: impl Fn(&T) -> &str) {
    let mine = std::mem::take(own);
    own.extend(
        job.iter()
            .filter(|g| !mine.iter().any(|o| name(o) == name(g)))
            .cloned(),
    );
    own.extend(mine);
}

/// The outputs a job's steps declare, read without reporting anything:
/// the ones with a valid name and type, for the jobs that need it. The
/// job's own compilation reports the rest.
pub(super) fn declared_outputs(job: &Node) -> Vec<(String, String)> {
    let Some(Kind::Seq(steps)) = job.get("steps").map(|n| &n.kind) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for step in steps {
        let Some(Kind::Map(decls)) = step.get("outputs").map(|n| &n.kind) else {
            continue;
        };
        for (k, v) in decls {
            if let (Kind::Scalar(name), Kind::Scalar(ty)) = (&k.kind, &v.kind)
                && output_name_problem(&name.value).is_none()
                && let Some(ty) = output_type(&ty.value)
                && !out.iter().any(|(n, _)| *n == name.value)
            {
                out.push((name.value.clone(), ty.to_string()));
            }
        }
    }
    out
}

/// Why `name` can't name an output, if it can't.
pub(super) fn output_name_problem(name: &str) -> Option<String> {
    if !is_ident(name) {
        return Some(format!(
            "{name:?} is not a valid output name (letters, digits and _, not starting with a digit)"
        ));
    }
    if CEL_RESERVED.contains(&name) {
        return Some(format!(
            "{name:?} is a reserved word in expressions; pick another name"
        ));
    }
    None
}

/// The output type `ty` names, spaces ignored: one of [`OUTPUT_TYPES`].
pub(super) fn output_type(ty: &str) -> Option<&'static str> {
    let ty: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    OUTPUT_TYPES.iter().copied().find(|t| *t == ty)
}

impl Compiler<'_> {
    /// A job's `cache:`: a list of preset names and `{paths, key_files}`
    /// mappings (pipeline-format.md, section 7).
    pub(super) fn dependency_caches(&mut self, n: &Node, job: &str) -> Vec<ir::DependencyCache> {
        let what = format!("{job}: cache");
        let Kind::Seq(items) = &n.kind else {
            self.diags.add(
                n.pos,
                format!(
                    "{what} must be a list of presets ({}) or {{paths, key_files}} entries",
                    presets::cache_presets().join(", ")
                ),
            );
            return Vec::new();
        };
        let mut out: Vec<ir::DependencyCache> = Vec::new();
        for item in items {
            let mut c = if item.is_null() {
                self.diags.add(
                    item.pos,
                    format!("{what}: an empty entry; give paths and key_files, or a preset name"),
                );
                continue;
            } else if let Kind::Scalar(name) = &item.kind {
                match presets::cache_preset(&name.value) {
                    Some(c) => c,
                    None => {
                        let known = presets::cache_presets();
                        let hint = did_you_mean(&name.value, &known);
                        self.diags.add(
                            item.pos,
                            format!(
                                "{what}: unknown preset {:?}{hint}; built in: {}",
                                name.value,
                                known.join(", ")
                            ),
                        );
                        continue;
                    }
                }
            } else {
                let entries = self.mapping(item, &what);
                if entries.is_empty() {
                    // `mapping` has already reported anything but `{}`.
                    if matches!(&item.kind, Kind::Map(pairs) if pairs.is_empty()) {
                        self.diags.add(
                            item.pos,
                            format!(
                                "{what}: an empty entry; give paths and key_files, or a preset name"
                            ),
                        );
                    }
                    continue;
                }
                self.check_keys(&entries, super::keys::CACHE_ENTRY_KEYS, &[], &what);
                let mut c = ir::DependencyCache::default();
                for e in &entries {
                    match e.key.as_str() {
                        "paths" => c.paths = self.string_list(&e.value, &format!("{what}: paths")),
                        "key_files" => {
                            c.key_files = self.string_list(&e.value, &format!("{what}: key_files"))
                        }
                        _ => {}
                    }
                }
                // Without key files an entry's key never changes, so it
                // would be saved once and never refreshed.
                for (key, list) in [("paths", &c.paths), ("key_files", &c.key_files)] {
                    if list.is_empty() {
                        self.diags.add(
                            item.pos,
                            format!("{what}: needs at least one entry in {key}"),
                        );
                    }
                }
                let problems: Vec<String> = c
                    .paths
                    .iter()
                    .filter_map(|p| presets::check_path(p).err())
                    .chain(
                        c.key_files
                            .iter()
                            .filter_map(|k| presets::check_key_file(k).err()),
                    )
                    .collect();
                for p in problems {
                    self.diags.add(item.pos, format!("{what}: {p}"));
                }
                c
            };
            if out
                .iter()
                .any(|o| o.paths == c.paths && o.origin == c.origin)
            {
                self.diags
                    .add(item.pos, format!("{what}: the same entry is listed twice"));
                continue;
            }
            c.location = loc(item.pos);
            out.push(c);
        }
        out
    }

    /// A step's `outputs:`: a mapping from names to types.
    pub(super) fn step_outputs(&mut self, n: &Node, what: &str) -> Vec<ir::StepOutput> {
        let what = format!("{what}: outputs");
        if matches!(n.kind, Kind::Seq(_)) {
            self.diags.add(
                n.pos,
                format!(
                    "{what}: file paths are listed in `files:`; `outputs:` declares typed values, such as {{version: string}}"
                ),
            );
            return Vec::new();
        }
        let mut out: Vec<ir::StepOutput> = Vec::new();
        for e in self.mapping(n, &what) {
            if let Some(problem) = output_name_problem(&e.key) {
                self.diags.add(e.key_pos, format!("{what}: {problem}"));
                continue;
            }
            let Some(ty) = self.scalar(&e.value, &format!("{what}: {}", e.key)) else {
                continue;
            };
            let Some(ty) = output_type(&ty) else {
                self.diags.add(
                    e.value.pos,
                    format!(
                        "{what}: {}: unknown type {ty:?}; an output is one of {}",
                        e.key,
                        OUTPUT_TYPES.join(", ")
                    ),
                );
                continue;
            };
            out.push(ir::StepOutput {
                name: e.key,
                r#type: ty.to_string(),
                ..Default::default()
            });
        }
        out
    }

    /// Adds the job's `secrets:` and `identity:` to every step (a step's
    /// own grant of the same name wins), then checks each step's grants as
    /// a whole.
    pub(super) fn grant_secrets(
        &mut self,
        j: &mut ir::Job,
        job_secrets: &[ir::StepSecret],
        job_identities: &[ir::StepIdentity],
        what: &str,
        job_pos: Pos,
    ) {
        for (i, step) in j.steps.iter_mut().enumerate() {
            with_job_grants(job_secrets, &mut step.secrets, |g| &g.name);
            with_job_grants(job_identities, &mut step.identities, |g| &g.name);
            let what = format!("{what}: step {}", i + 1);
            let pos = step.location.as_option().map_or(job_pos, pos_of);
            // A component's needs: are what its step must be granted.
            let manifest = step
                .component
                .as_option()
                .and_then(|c| self.components.get(&c.origin).cloned().flatten());
            if let Some(m) = manifest {
                // Matched on the file name, the name the step sees: a grant's
                // `as:`, or a template's name when its caller maps it.
                for name in &m.secrets {
                    if !step.secrets.iter().any(|g| crate::secret_file(g) == name) {
                        self.diags.add(
                            pos,
                            format!(
                                "{what}: {} needs secret {name}; grant it with secrets: [{name}], or one of yours as it: secrets: [{{name: MY_SECRET, as: {name}}}]",
                                m.ir.origin
                            ),
                        );
                    }
                }
                for name in &m.identities {
                    if !step.identities.iter().any(|g| &g.name == name) {
                        self.diags.add(
                            pos,
                            format!(
                                "{what}: {} needs identity {name}; grant it with identity:",
                                m.ir.origin
                            ),
                        );
                    }
                }
            }
            if step.secrets.is_empty() && step.identities.is_empty() {
                continue;
            }
            if step.cache.is_set() {
                let has = if step.secrets.is_empty() {
                    "identity"
                } else {
                    "secrets"
                };
                self.diags.add(
                    pos,
                    format!(
                        "{what}: a step that has {has} is never cached, so it can't have cache:"
                    ),
                );
            }
            let mut files: Vec<&ir::StepSecret> = Vec::new();
            for g in &step.secrets {
                let file = crate::secret_file(g);
                if let Some(other) = files.iter().find(|o| crate::secret_file(o) == file) {
                    self.diags.add(
                        pos,
                        format!(
                            "{what}: secrets {} and {} are both granted as {file}; a name in $HOD_SECRETS is one secret",
                            other.name, g.name
                        ),
                    );
                } else {
                    files.push(g);
                }
            }
            let mut seen: Vec<(&str, &str)> = Vec::new();
            for g in step.secrets.iter().filter(|g| !g.env.is_empty()) {
                if let Some((_, other)) = seen.iter().find(|(env, _)| *env == g.env) {
                    self.diags.add(
                        pos,
                        format!(
                            "{what}: secrets {other} and {} both set {}; a variable comes from one secret",
                            g.name, g.env
                        ),
                    );
                } else if step.env.contains_key(&g.env) || j.env.contains_key(&g.env) {
                    self.diags.add(
                        pos,
                        format!(
                            "{what}: {} is set by env: and by secret {}; use one",
                            g.env, g.name
                        ),
                    );
                }
                seen.push((&g.env, &g.name));
            }
        }
    }

    /// `secrets:` grants, on a job or a step: names, or `{ name, as, env }`
    /// to give the step the secret under another name (`as`: its file in
    /// `$HOD_SECRETS`, such as the name a component asks for) or to also put
    /// the value in a variable.
    pub(super) fn secrets(&mut self, n: &Node, what: &str) -> Vec<ir::StepSecret> {
        let items = match &n.kind {
            Kind::Seq(items) if !items.is_empty() => items,
            Kind::Alias => {
                self.diags
                    .add(n.pos, format!("{what}: YAML aliases are not supported"));
                return Vec::new();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!("{what} must be a non-empty list of secret names, such as [NPM_TOKEN]"),
                );
                return Vec::new();
            }
        };
        let mut out: Vec<ir::StepSecret> = Vec::new();
        for item in items {
            let (name, file, env) = if matches!(item.kind, Kind::Map(_)) {
                let entries = self.mapping(item, what);
                self.check_keys(&entries, super::keys::SECRET_KEYS, &[], what);
                let (mut name, mut file, mut env) = (None, None, None);
                for e in &entries {
                    match e.key.as_str() {
                        "name" => name = self.scalar(&e.value, &format!("{what}: name")),
                        "as" => file = self.scalar(&e.value, &format!("{what}: as")),
                        "env" => env = self.scalar(&e.value, &format!("{what}: env")),
                        _ => {}
                    }
                }
                let Some(name) = name else {
                    if !entries.iter().any(|e| e.key == "name") {
                        self.diags
                            .add(item.pos, format!("{what}: missing required key \"name\""));
                    }
                    continue;
                };
                (name, file, env)
            } else {
                match self.scalar(item, &format!("{what} item")) {
                    Some(name) => (name, None, None),
                    None => continue,
                }
            };
            if !is_ident(&name) {
                self.diags.add(
                    item.pos,
                    format!("{what}: {name:?} is not a valid secret name, such as NPM_TOKEN"),
                );
                continue;
            }
            if out.iter().any(|s| s.name == name) {
                self.diags
                    .add(item.pos, format!("{what}: {name} is granted twice"));
                continue;
            }
            // No `as:` keeps the secret's own name, and so does `as:` it.
            let file = match file {
                None => String::new(),
                Some(f) if f.trim().is_empty() => {
                    self.diags
                        .add(item.pos, format!("{what}: as must not be empty"));
                    continue;
                }
                Some(f) if !is_ident(&f) => {
                    self.diags.add(
                        item.pos,
                        format!("{what}: as {f:?} is not a valid secret name, such as NPM_TOKEN"),
                    );
                    continue;
                }
                Some(f) if f == name => String::new(),
                Some(f) => f,
            };
            // No `env:` is a file-only grant; an empty one is a mistake.
            if env.as_deref().is_some_and(|e| e.trim().is_empty()) {
                self.diags
                    .add(item.pos, format!("{what}: env must not be empty"));
                continue;
            }
            let env = env.unwrap_or_default();
            if !env.is_empty() {
                if !is_ident(&env) {
                    self.diags.add(
                        item.pos,
                        format!("{what}: env {env:?} is not a valid variable name"),
                    );
                    continue;
                }
                if crate::hod_sets(&env) {
                    self.diags.add(
                        item.pos,
                        format!("{what}: {env} is set by Hod and can't be changed"),
                    );
                    continue;
                }
            }
            out.push(ir::StepSecret {
                name,
                env,
                file,
                ..Default::default()
            });
        }
        out
    }

    /// `identity:` grants, on a job or a step: `{ audience }`, or a list
    /// of `{ name, audience }` for several tokens. Each is a file named
    /// after the grant (`token` by default) in /run/hod/identity.
    pub(super) fn identities(&mut self, n: &Node, what: &str) -> Vec<ir::StepIdentity> {
        let items: Vec<&Node> = match &n.kind {
            Kind::Map(_) => vec![n],
            Kind::Seq(items) if !items.is_empty() => items.iter().collect(),
            Kind::Alias => {
                self.diags
                    .add(n.pos, format!("{what}: YAML aliases are not supported"));
                return Vec::new();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what} must be {{ audience: ... }} or a list of {{ name, audience }}, such as {{ audience: sts.amazonaws.com }}"
                    ),
                );
                return Vec::new();
            }
        };
        let mut out: Vec<ir::StepIdentity> = Vec::new();
        for item in items {
            if !matches!(item.kind, Kind::Map(_)) {
                self.diags.add(
                    item.pos,
                    format!("{what}: each grant is a map such as {{ name: aws, audience: sts.amazonaws.com }}"),
                );
                continue;
            }
            let entries = self.mapping(item, what);
            self.check_keys(&entries, super::keys::IDENTITY_KEYS, &[], what);
            let (mut name, mut audience) = (None, None);
            for e in &entries {
                match e.key.as_str() {
                    "name" => name = self.scalar(&e.value, &format!("{what}: name")),
                    "audience" => audience = self.scalar(&e.value, &format!("{what}: audience")),
                    _ => {}
                }
            }
            let name = name.unwrap_or_else(|| "token".to_string());
            let Some(audience) = audience.filter(|a| !a.trim().is_empty()) else {
                self.diags.add(
                    item.pos,
                    format!("{what}: an audience is required, such as sts.amazonaws.com"),
                );
                continue;
            };
            if !is_ident(&name) {
                self.diags.add(
                    item.pos,
                    format!("{what}: {name:?} is not a valid name, such as aws"),
                );
                continue;
            }
            if out.iter().any(|g| g.name == name) {
                let hint = if name == "token" {
                    "; give each grant a name"
                } else {
                    ""
                };
                self.diags
                    .add(item.pos, format!("{what}: {name} is granted twice{hint}"));
                continue;
            }
            out.push(ir::StepIdentity {
                name,
                audience,
                ..Default::default()
            });
        }
        out
    }

    pub(super) fn step(&mut self, n: &Node, job: &str, index: usize, scope: Scope<'_>) -> ir::Step {
        let what = format!("{job}: step {index}");
        let mut s = ir::Step {
            location: loc(n.pos),
            ..Default::default()
        };
        let entries = self.mapping(n, &what);
        self.check_keys(&entries, STEP_KEYS, STEP_FUTURE, &what);
        let mut have_run = false;
        // The component first: `with:` is checked against its inputs.
        let manifest = entries
            .iter()
            .find(|e| e.key == "uses")
            .and_then(|e| {
                let m = self.component(&e.value, &what)?;
                if m.template.is_some() {
                    self.diags.add(
                        e.value.pos,
                        format!(
                            "{what}: uses: {} is a template, which makes jobs: use it as a job's uses:, not a step's",
                            m.ir.origin
                        ),
                    );
                    return None;
                }
                self.not_a_guard(&m, &what, e.value.pos).then_some(m)
            });
        self.unread_step = manifest.is_none() && entries.iter().any(|e| e.key == "uses");
        for f in &entries {
            match f.key.as_str() {
                "id" => {
                    let id = self
                        .scalar(&f.value, &format!("{what}: id"))
                        .unwrap_or_default();
                    match output_name_problem(&id) {
                        Some(p) => self.diags.add(
                            f.value.pos,
                            format!("{what}: id: {}", p.replace("output name", "step id")),
                        ),
                        None => s.id = id,
                    }
                }
                "name" => {
                    s.name = self
                        .scalar(&f.value, &format!("{what}: name"))
                        .unwrap_or_default()
                }
                "run" => {
                    have_run = true;
                    s.run = self
                        .scalar(&f.value, &format!("{what}: run"))
                        .unwrap_or_default();
                    if s.run.contains("${{") {
                        self.diags.add(
                            f.value.pos,
                            format!(
                                "{what}: run must not contain ${{{{ }}}} expressions; \
                                 pass values through env and read them as $VARS (ADR-0002)"
                            ),
                        );
                    }
                }
                "dir" => {
                    s.dir = self
                        .scalar(&f.value, &format!("{what}: dir"))
                        .unwrap_or_default()
                }
                "env" => s.env = self.env(&f.value, &format!("{what}: env"), scope),
                "if" => {
                    if let Some(x) = self.expr(&f.value, format!("{what}: if"), Want::Bool, scope) {
                        s.condition = MessageField::some(x);
                    }
                }
                "cache" => {
                    let entries = self.mapping(&f.value, &format!("{what}: cache"));
                    self.check_keys(
                        &entries,
                        super::keys::STEP_CACHE_KEYS,
                        &[],
                        &format!("{what}: cache"),
                    );
                    let mut cache = ir::StepCache::default();
                    for x in &entries {
                        cache.inputs = self.string_list(&x.value, &format!("{what}: cache.inputs"));
                    }
                    if cache.inputs.is_empty() {
                        self.diags.add(
                            f.value.pos,
                            format!("{what}: cache needs at least one entry in inputs"),
                        );
                    }
                    s.cache = MessageField::some(cache);
                }
                "files" => s.files = self.string_list(&f.value, &format!("{what}: files")),
                "outputs" => s.outputs = self.step_outputs(&f.value, &what),
                "timeout" => {
                    s.timeout_ms = self
                        .duration(&f.value, &format!("{what}: timeout"))
                        .unwrap_or_default()
                }
                "allow_failure" => {
                    let w = format!("{what}: allow_failure");
                    if let Some(a) = self.allow_failure(&f.value, &w) {
                        s.allow_failure = MessageField::some(a);
                    }
                }
                "secrets" => s.secrets = self.secrets(&f.value, &format!("{what}: secrets")),
                "identity" => {
                    s.identities = self.identities(&f.value, &format!("{what}: identity"))
                }
                "push" => {
                    s.push = self.string_list(&f.value, &format!("{what}: push"));
                    if s.push.is_empty() {
                        self.diags.add(
                            f.value.pos,
                            format!(
                                "{what}: push needs at least one ref pattern, such as refs/tags/v*"
                            ),
                        );
                    }
                    for p in &s.push {
                        if let Some(e) = crate::push::pattern_error(p) {
                            self.diags.add(f.value.pos, format!("{what}: push: {e}"));
                        }
                    }
                }
                _ => {}
            }
        }
        if !s.push.is_empty() && s.cache.is_set() {
            let pos = entries
                .iter()
                .find(|e| e.key == "cache")
                .map_or(n.pos, |e| e.key_pos);
            self.diags.add(
                pos,
                format!("{what}: a step that pushes has side effects, so it can't have cache:"),
            );
        }
        let uses = entries.iter().find(|e| e.key == "uses");
        let with = entries.iter().find(|e| e.key == "with");
        match (uses, have_run) {
            (None, false) => self.diags.add(
                n.pos,
                format!("{what}: missing required key \"run\" (or \"uses\")"),
            ),
            (Some(u), true) => self.diags.add(
                u.key_pos,
                format!(
                    "{what}: a step has run: or uses:, not both; a component's code is its own"
                ),
            ),
            _ => {}
        }
        if let (None, Some(w)) = (uses, with) {
            self.diags.add(
                w.key_pos,
                format!("{what}: with: passes inputs to a component, so it needs uses:"),
            );
        }
        if uses.is_some()
            && let Some(c) = entries.iter().find(|e| e.key == "cache")
        {
            self.diags.add(
                c.key_pos,
                format!("{what}: a uses: step can't have cache:; whether a component is cached is up to its component.yaml"),
            );
        }
        // Push credentials would go to the component's code; not until a
        // component that publishes needs them.
        if uses.is_some()
            && let Some(p) = entries.iter().find(|e| e.key == "push")
        {
            self.diags.add(
                p.key_pos,
                format!("{what}: a uses: step can't have push: yet; push from a run: step"),
            );
        }
        if let Some(m) = &manifest {
            s.with = self.with_inputs(with.map(|w| &w.value), m, &what, n.pos, scope);
            self.redeclared_outputs(&s.outputs, m, &what, n.pos);
            s.component = MessageField::some(m.ir.clone());
            if s.name.is_empty() {
                s.name = if m.ir.name.is_empty() {
                    m.ir.origin.clone()
                } else {
                    m.ir.name.clone()
                };
            }
        }
        if s.name.is_empty() {
            s.name = first_line(&s.run, 60);
        }
        s
    }

    /// A `uses:` step's `outputs:` re-declare component outputs, for the
    /// jobs that need this one: each must be one of them, with its type.
    /// Reported at the step, `pos`.
    fn redeclared_outputs(
        &mut self,
        outputs: &[ir::StepOutput],
        m: &super::component::Manifest,
        what: &str,
        pos: Pos,
    ) {
        for o in outputs {
            match m.ir.outputs.iter().find(|c| c.name == o.name) {
                Some(c) if c.r#type == o.r#type => {}
                Some(c) => self.diags.add(
                    pos,
                    format!(
                        "{what}: outputs: {} is a {} in {}, not a {}",
                        o.name, c.r#type, m.ir.origin, o.r#type
                    ),
                ),
                None => {
                    let names: Vec<&str> = m.ir.outputs.iter().map(|c| c.name.as_str()).collect();
                    let has = if names.is_empty() {
                        "it has none".to_string()
                    } else {
                        format!("it has {}", names.join(", "))
                    };
                    self.diags.add(
                        pos,
                        format!(
                            "{what}: outputs: {} has no output {:?}; {has}",
                            m.ir.origin, o.name
                        ),
                    );
                }
            }
        }
    }
}
