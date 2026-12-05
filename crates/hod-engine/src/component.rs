//! Running a step's component (design/components.md, sections 4–5):
//! its copy taken when the job starts, the step's inputs, outputs and
//! exports directory, the script that starts it, and the exports it leaves
//! for later steps.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use hod_executor::{COMPONENTS, STEPS};
use hod_pipeline::ir;
use sha2::Digest;

use crate::Masker;

/// Most bytes a component may export, all lines together.
const MAX_EXPORT_BYTES: u64 = 64 << 10;

/// Where one component step's files are: here, and where the step runs.
pub(crate) struct Slot {
    /// The component's copy, `$HOD_COMPONENT_DIR`.
    pub dir_in: String,
    /// The step's directory here, and where the step runs: `inputs/`,
    /// `inputs.json`, `outputs/` and `exports`.
    pub step: PathBuf,
    /// The steps directory `step` is in: the bind mount, which a step can't
    /// replace (it can replace `step`, with a link).
    pub root: PathBuf,
    pub step_in: String,
    /// The hash of the component's files, for step cache keys.
    pub hash: String,
}

impl Slot {
    /// The step's directory, beneath the steps directory.
    pub(crate) fn step(&self) -> crate::beneath::Beneath {
        crate::beneath::Beneath {
            root: self.root.clone(),
            path: self.step.clone(),
        }
    }
}

/// What the job's component steps set up, per step: a slot for each
/// component step, the copies for [`hod_executor::JobSpec::components`], and
/// the steps directory for [`hod_executor::JobSpec::steps_dir`].
pub(crate) type Prepared = (Vec<Option<Slot>>, Vec<(PathBuf, String)>, Option<PathBuf>);

/// Copies each component a step of the job runs out of the source, so a step
/// can't change what a later one runs, and makes the steps' directories
/// under `dir` (the job's: `<run>/components/<job>`, `<run>/steps/<job>`).
pub(crate) fn prepare(
    steps: &[Option<&ir::Component>],
    source: &crate::files::Source,
    published: &BTreeMap<String, PathBuf>,
    components_dir: &Path,
    steps_dir: &Path,
    in_docker: bool,
) -> Result<Prepared, String> {
    if steps.iter().all(Option::is_none) {
        return Ok((steps.iter().map(|_| None).collect(), Vec::new(), None));
    }
    let _ = fs::remove_dir_all(components_dir);
    let _ = fs::remove_dir_all(steps_dir);
    let mut slots = Vec::with_capacity(steps.len());
    let mut mounts = Vec::new();
    for (i, c) in steps.iter().enumerate() {
        let Some(c) = c else {
            slots.push(None);
            continue;
        };
        let name = (i + 1).to_string();
        let copy = components_dir.join(&name);
        let copied = match c.published.as_option() {
            Some(p) => match published.get(&p.digest) {
                Some(from) => crate::files::copy_entry(from, &copy).map_err(|e| e.to_string()),
                None => Err(format!("{} wasn't fetched", p.digest)),
            },
            None => snapshot(source, Path::new(c.origin.trim_start_matches("./")), &copy),
        };
        copied.map_err(|e| format!("copying component {}: {e}", c.origin))?;
        let mut h = sha2::Sha256::new();
        crate::files::hash_tree(&copy, &mut h)
            .map_err(|e| format!("hashing component {}: {e}", c.origin))?;
        let hash = hex::encode(h.finalize());
        let step = steps_dir.join(&name);
        fs::create_dir_all(&step).map_err(|e| format!("step directory: {e}"))?;
        let (dir_in, step_in) = if in_docker {
            (format!("{COMPONENTS}/{name}"), format!("{STEPS}/{name}"))
        } else {
            (
                copy.to_string_lossy().into_owned(),
                step.to_string_lossy().into_owned(),
            )
        };
        mounts.push((copy, name));
        slots.push(Some(Slot {
            dir_in,
            step,
            root: steps_dir.to_path_buf(),
            step_in,
            hash,
        }));
    }
    Ok((slots, mounts, Some(steps_dir.to_path_buf())))
}

/// Copies the source's files under the component's directory `dir` to
/// `to`, keeping their modes. The directory may be a link inside the
/// repository. A link that points inside the component stays a link; one
/// that points elsewhere in the repository is followed and its target
/// copied in, since only the component's directory is mounted; one that
/// leaves the repository is refused (the compiler refuses it first).
fn snapshot(source: &crate::files::Source, dir: &Path, to: &Path) -> Result<(), String> {
    use hod_pipeline::files::{FileKind, FsFiles, link_target, resolve};
    let repo = FsFiles::new(&source.root);
    let dir = dir.to_string_lossy();
    let real = match resolve(&repo, &dir)? {
        Some((p, FileKind::Dir)) => p,
        _ => return Err(format!("{dir} isn't a directory in the source")),
    };
    let io = |e: std::io::Error| e.to_string();
    fs::create_dir_all(to).map_err(io)?;
    for f in &source.files {
        let Ok(rel) = f.strip_prefix(&real) else {
            continue;
        };
        let (src, dst) = (source.root.join(f), to.join(rel));
        let is_link = src
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            crate::files::copy_entry(&src, &dst).map_err(io)?;
            continue;
        }
        let path = f.to_string_lossy();
        let target = fs::read_link(&src)
            .map_err(io)?
            .to_string_lossy()
            .into_owned();
        let inside = link_target(&path, &target).ok_or_else(|| {
            format!("{path} -> {target}: a link in a component must point inside the repository")
        })?;
        if inside.starts_with(&format!("{real}/")) {
            crate::files::copy_entry(&src, &dst).map_err(io)?;
        } else {
            let Some((resolved, _)) = resolve(&repo, &path)? else {
                return Err(format!("{path} -> {target}: the link points at nothing"));
            };
            crate::files::copy_entry(&source.root.join(resolved), &dst).map_err(io)?;
        }
    }
    Ok(())
}

/// Empties the step's directory and writes its inputs: one file each, and
/// all of them as one JSON object. `inputs` are (name, type, value), values
/// already checked against their types.
pub(crate) fn write_inputs(slot: &Slot, inputs: &[(String, String, String)]) -> Result<(), String> {
    use crate::beneath::{create_dir_all, remove_all, write};
    let fail = |e: std::io::Error| format!("step directory: {e}");
    let root = &slot.root;
    // An earlier step may have left anything here, links included.
    remove_all(root, &slot.step).map_err(fail)?;
    create_dir_all(root, &slot.step.join("inputs")).map_err(fail)?;
    create_dir_all(root, &slot.step.join("outputs")).map_err(fail)?;
    write(root, &slot.step.join("exports"), b"").map_err(fail)?;
    for (name, _, value) in inputs {
        write(root, &slot.step.join("inputs").join(name), value.as_bytes()).map_err(fail)?;
    }
    let text = inputs_json(inputs);
    write(root, &slot.step.join("inputs.json"), text.as_bytes()).map_err(fail)
}

/// A component's inputs (name, type, value) as `inputs.json`: each one
/// typed as declared, or a string if it doesn't read as its type. Guards
/// get theirs the same way.
pub(crate) fn inputs_json(inputs: &[(String, String, String)]) -> String {
    let json: serde_json::Map<String, serde_json::Value> = inputs
        .iter()
        .map(|(name, ty, value)| {
            let v = hod_pipeline::outputs::parse(ty, value.as_bytes())
                .map(|v| hod_pipeline::outputs::to_json(&v))
                .unwrap_or_else(|_| serde_json::Value::String(value.clone()));
            (name.clone(), v)
        })
        .collect();
    serde_json::Value::Object(json).to_string()
}

/// A component's inputs as `HOD_INPUT_<NAME>` variables, for components
/// and guards alike.
pub(crate) fn input_vars(
    inputs: &[(String, String, String)],
) -> impl Iterator<Item = (String, String)> + '_ {
    inputs.iter().map(|(name, _, value)| {
        (
            format!("HOD_INPUT_{}", name.to_ascii_uppercase()),
            value.clone(),
        )
    })
}

/// The variables a component step gets besides the job's and its own.
pub(crate) fn env(slot: &Slot, inputs: &[(String, String, String)]) -> Vec<(String, String)> {
    let mut env = vec![
        ("HOD_COMPONENT_DIR".to_string(), slot.dir_in.clone()),
        ("HOD_INPUTS".into(), format!("{}/inputs", slot.step_in)),
        ("HOD_EXPORTS".into(), format!("{}/exports", slot.step_in)),
        ("HOD_OUTPUTS".into(), format!("{}/outputs", slot.step_in)),
    ];
    env.extend(input_vars(inputs));
    env
}

/// The script that starts `entrypoint` of component `c`, after checking
/// the commands it `requires:` are there.
pub(crate) fn script(c: &ir::Component, entrypoint: &str) -> String {
    let mut s = String::new();
    for r in &c.requires {
        s.push_str(&format!(
            "command -v {q} >/dev/null 2>&1 || {{ echo {msg} >&2; exit 127; }}\n",
            q = quote(r),
            msg = quote(&format!(
                "hod: {} needs {r}, which this job's image doesn't have",
                c.origin
            )),
        ));
    }
    let path = if entrypoint.starts_with('/') {
        quote(entrypoint)
    } else {
        format!("\"$HOD_COMPONENT_DIR\"/{}", quote(entrypoint))
    };
    if c.shell.is_empty() {
        s.push_str(&format!("exec {path}\n"));
    } else {
        s.push_str(&format!("exec {} {path}\n", quote(&c.shell)));
    }
    s
}

/// `s` in single quotes for sh.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// What the job's components exported so far, for the steps after them.
#[derive(Default)]
pub(crate) struct Exports {
    /// Variables, by name: one component exports each.
    pub env: BTreeMap<String, String>,
    /// Directories for PATH, the latest first.
    pub path: Vec<String>,
}

impl Exports {
    /// Adds what the component of a step that succeeded wrote to its
    /// `exports` file, checked against what its `component.yaml` declares.
    pub(crate) fn read(
        &mut self,
        slot: &Slot,
        c: &ir::Component,
        masker: &Masker,
    ) -> Result<(), String> {
        let file = slot.step.join("exports");
        let max = usize::try_from(MAX_EXPORT_BYTES).unwrap_or(usize::MAX);
        let (raw, size) = match crate::beneath::read_limited(&slot.root, &file, max) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), 0),
            Err(e) => return Err(format!("{}'s exports: {e}", c.origin)),
        };
        if size > MAX_EXPORT_BYTES {
            return Err(format!(
                "{} exported {size} bytes, over the limit of {MAX_EXPORT_BYTES}",
                c.origin
            ));
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        // The compiler refuses exports: on runs: container; this holds
        // whatever the IR says, cache-restored exports included.
        if c.runs == ir::ComponentRuns::COMPONENT_RUNS_CONTAINER
            && text.lines().any(|l| !l.trim().is_empty())
        {
            return Err(format!(
                "{} runs in a container of its own, so it can't export to later steps; use outputs",
                c.origin
            ));
        }
        let declared = c.exports.as_option();
        let mut env = Vec::new();
        let mut path = Vec::new();
        for (n, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let at = format!("$HOD_EXPORTS line {}", n + 1);
            let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(line)
            else {
                return Err(format!(
                    "{at}: write one JSON object per line, {{\"env\": NAME, \"value\": VALUE}} or {{\"path\": DIR}}"
                ));
            };
            let get = |k: &str| m.get(k).and_then(serde_json::Value::as_str);
            match (get("env"), get("value"), get("path"), m.len()) {
                (Some(name), Some(value), None, 2) => {
                    if !declared.is_some_and(|x| x.env.iter().any(|e| e == name)) {
                        return Err(format!(
                            "{at}: {} exports {name}, which its component.yaml doesn't declare in exports: env",
                            c.origin
                        ));
                    }
                    if masker.contains(value) {
                        return Err(format!(
                            "{at}: {name} holds a secret; exports are passed to every later step in the clear"
                        ));
                    }
                    env.push((name.to_string(), value.to_string()));
                }
                (None, None, Some(dir), 1) => {
                    if !declared.is_some_and(|x| x.path) {
                        return Err(format!(
                            "{at}: {} adds to PATH, which its component.yaml doesn't declare (exports: path: true)",
                            c.origin
                        ));
                    }
                    if !dir.starts_with('/') || dir.contains(':') {
                        return Err(format!(
                            "{at}: {dir:?}: a PATH entry is an absolute directory, without \":\""
                        ));
                    }
                    path.push(dir.to_string());
                }
                _ => {
                    return Err(format!(
                        "{at}: write {{\"env\": NAME, \"value\": VALUE}} or {{\"path\": DIR}}"
                    ));
                }
            }
        }
        self.env.extend(env);
        for dir in path {
            self.path.retain(|p| *p != dir);
            self.path.insert(0, dir);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A runs: container component exports nothing, whatever its IR
    /// declares: an export could only point later steps at the workspace.
    #[test]
    fn a_container_component_exports_nothing() {
        let root = std::env::temp_dir().join(format!("hod-exports-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let step = root.join("0");
        fs::create_dir_all(&step).unwrap();
        fs::write(step.join("exports"), "{\"path\":\"/workspace/.x\"}\n").unwrap();
        let slot = Slot {
            dir_in: String::new(),
            step,
            root: root.clone(),
            step_in: String::new(),
            hash: String::new(),
        };
        let mut c = ir::Component {
            origin: "./c".into(),
            runs: ir::ComponentRuns::COMPONENT_RUNS_CONTAINER.into(),
            exports: buffa::MessageField::some(ir::ComponentExports {
                path: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let masker = Masker::new(std::iter::empty::<&str>());
        let mut x = Exports::default();
        let e = x.read(&slot, &c, &masker).unwrap_err();
        assert!(e.contains("can't export to later steps"), "{e}");
        assert!(x.path.is_empty());

        // The same line from runs: job is taken.
        c.runs = ir::ComponentRuns::COMPONENT_RUNS_JOB.into();
        x.read(&slot, &c, &masker).unwrap();
        assert_eq!(x.path, ["/workspace/.x"]);
        let _ = fs::remove_dir_all(&root);
    }
}
