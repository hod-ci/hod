//! Dependency caches (pipeline-format.md, section 7): a job's `cache:`
//! folders, restored just before the first step that runs and saved after
//! the job succeeds. They only make a job faster, so every failure here is a
//! log line, never a job failure.

use std::fs;
use std::path::{Path, PathBuf};

use kiln_api::Chain;
use kiln_executor::{JobEnv, StepSpec};
use kiln_pipeline::ir;
use sha2::{Digest, Sha256};

use crate::files::{self, Inputs};
use crate::storage::Storage;

/// Where one cached path lives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// Inside the workspace, relative to it: copied on this machine.
    Workspace(PathBuf),
    /// An absolute path in the job's environment: copied in and out.
    Env(String),
}

#[derive(Debug)]
struct Entry {
    name: String,
    family: String,
    key: String,
    places: Vec<Place>,
    /// The restored entry was this key's, so there is nothing to save.
    exact: bool,
}

/// A job's dependency caches.
#[derive(Debug, Default)]
pub(crate) struct DepCaches {
    entries: Vec<Entry>,
    /// Restoring was tried (a step ran), so saving is worth it.
    restored: bool,
}

/// What [`DepCaches`] logs to: the setup log or a step's.
pub(crate) type Log<'a> = &'a mut dyn FnMut(&str);

impl DepCaches {
    /// Works out each cache's paths in the job's environment, and its key.
    /// `identity` is what the steps run on, `env` the job's environment
    /// variables.
    pub(crate) fn prepare(
        caches: &[ir::DependencyCache],
        job: &str,
        identity: &str,
        env: &[(String, String)],
        job_env: &mut dyn JobEnv,
        workspace: &Path,
        log: Log<'_>,
    ) -> DepCaches {
        let mut out = DepCaches::default();
        if caches.is_empty() {
            return out;
        }
        let paths: Vec<&String> = caches.iter().flat_map(|c| &c.paths).collect();
        let resolved = match expand(&paths, env, job_env) {
            Ok(r) => r,
            Err(e) => {
                log(&format!("dependency cache: off: {e}"));
                return out;
            }
        };
        let (ws, resolved) = resolved;
        let mut next = resolved.into_iter();
        for c in caches {
            let name = cache_name(c);
            let mut places = Vec::new();
            for written in &c.paths {
                let Some(path) = next.next() else { break };
                match place(&path, &ws) {
                    Ok(Place::Env(_)) if !job_env.can_copy() => log(&format!(
                        "cache {name}: {written} is outside the workspace; \
                         on this executor only workspace paths are cached"
                    )),
                    Ok(p) => places.push(p),
                    Err(e) => log(&format!("cache {name}: {written}: {e}; not cached")),
                }
            }
            if places.is_empty() {
                continue;
            }
            let mut fam = Sha256::new();
            fam.update(format!(
                "kiln dependency cache v1\n{identity}\n{job}\n{}\n",
                c.origin
            ));
            for p in &places {
                fam.update(format!("{p:?}\n"));
            }
            let family = hex(&fam.finalize());
            let mut key = Sha256::new();
            key.update(format!("{family}\n"));
            if let Err(e) = Inputs::new(&c.key_files)
                .and_then(|i| i.hash(workspace, &mut key).map_err(|e| e.to_string()))
            {
                log(&format!("cache {name}: key files: {e}; not cached"));
                continue;
            }
            out.entries.push(Entry {
                name,
                family,
                key: hex(&key.finalize()),
                places,
                exact: false,
            });
        }
        out
    }

    /// Restores every cache, the first time it is called.
    pub(crate) fn restore(
        &mut self,
        storage: &dyn Storage,
        job_env: &mut dyn JobEnv,
        workspace: &Path,
        log: Log<'_>,
    ) {
        if self.restored {
            return;
        }
        self.restored = true;
        for e in &mut self.entries {
            let found = match storage.deps_get(&e.family, &e.key) {
                Ok(Some(f)) => f,
                Ok(None) => {
                    log(&format!("cache {}: nothing to restore yet", e.name));
                    continue;
                }
                Err(err) => {
                    log(&format!("cache {}: unavailable: {err}", e.name));
                    continue;
                }
            };
            let (dir, exact) = found;
            let mut failed = None;
            for (i, p) in e.places.iter().enumerate() {
                let src = dir.join(format!("p{i}"));
                if src.symlink_metadata().is_err() {
                    continue;
                }
                let done = match p {
                    Place::Workspace(rel) => {
                        crate::beneath::copy_in(&src, workspace, &workspace.join(rel))
                            .map_err(|e| e.to_string())
                    }
                    Place::Env(abs) => job_env
                        .copy_in(&src, abs)
                        .map_err(|e| Chain(&e).to_string()),
                };
                if let Err(err) = done {
                    failed = Some(err);
                    break;
                }
            }
            match failed {
                Some(err) => log(&format!("cache {}: restoring failed: {err}", e.name)),
                None => {
                    e.exact = exact;
                    let how = if exact {
                        "restored"
                    } else {
                        "restored an older entry"
                    };
                    log(&format!("cache {}: {how} ({})", e.name, &e.key[..12]));
                }
            }
        }
    }

    /// Saves the caches that weren't restored from their own key, after the
    /// job succeeded. Nothing happens unless a step ran.
    pub(crate) fn save(
        &self,
        storage: &dyn Storage,
        job_env: &mut dyn JobEnv,
        workspace: &Path,
        stage: &Path,
        log: Log<'_>,
    ) {
        if !self.restored {
            return;
        }
        for e in self.entries.iter().filter(|e| !e.exact) {
            let staged = stage.join(format!("deps-{}", e.key));
            let _ = fs::remove_dir_all(&staged);
            let saved = (|| -> Result<bool, String> {
                fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
                let mut any = false;
                for (i, p) in e.places.iter().enumerate() {
                    let to = staged.join(format!("p{i}"));
                    any |= match p {
                        Place::Workspace(rel) => {
                            let src = workspace.join(rel);
                            match crate::beneath::symlink_metadata(workspace, &src) {
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                                Err(e) => return Err(e.to_string()),
                                Ok(_) => crate::beneath::copy_out(workspace, &src, &to)
                                    .map(|()| true)
                                    .map_err(|e| e.to_string())?,
                            }
                        }
                        Place::Env(abs) => job_env
                            .copy_out(abs, &to)
                            .map_err(|e| Chain(&e).to_string())?,
                    };
                }
                if any {
                    storage
                        .deps_put(&e.family, &e.key, &staged)
                        .map_err(|e| e.to_string())?;
                }
                Ok(any)
            })();
            let _ = fs::remove_dir_all(&staged);
            match saved {
                Ok(true) => log(&format!("cache {}: saved ({})", e.name, &e.key[..12])),
                Ok(false) => log(&format!(
                    "cache {}: its paths don't exist; nothing saved",
                    e.name
                )),
                Err(err) => log(&format!("cache {}: saving failed: {err}", e.name)),
            }
        }
    }
}

/// Expands `paths` in the job's environment with its shell, as steps see
/// them. Returns the workspace path there, then each path.
fn expand(
    paths: &[&String],
    env: &[(String, String)],
    job_env: &mut dyn JobEnv,
) -> Result<(String, Vec<String>), String> {
    let mut script = String::from("printf '%s\\n' \"$PWD\"");
    for p in paths {
        // The compiler allows only plain variables in paths; check again,
        // since this text goes into a shell.
        kiln_pipeline::presets::check_path(p)?;
        let p = match p.strip_prefix("~/") {
            Some(rest) => format!("$HOME/{rest}"),
            None => p.to_string(),
        };
        script.push_str(&format!(" \"{p}\""));
    }
    let mut lines = Vec::new();
    let spec = StepSpec {
        script,
        dir: String::new(),
        env: env.to_vec(),
        ..Default::default()
    };
    let code = job_env
        .run(&spec, &mut |l| lines.push(l.to_string()))
        .map_err(|e| Chain(&e).to_string())?
        .code;
    if code != 0 || lines.len() != paths.len() + 1 {
        return Err(format!(
            "expanding the paths failed (exit code {code}): {}",
            lines.join(" ")
        ));
    }
    let ws = lines.remove(0);
    Ok((ws, lines))
}

/// Where an expanded path lives, given the workspace's path `ws` in the
/// job's environment.
fn place(path: &str, ws: &str) -> Result<Place, String> {
    if !path.starts_with('/') {
        return Ok(Place::Workspace(files::relative(path)?));
    }
    let mut parts = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(format!("{path:?} has a .. segment")),
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err("it is /".into());
    }
    let norm = format!("/{}", parts.join("/"));
    let ws = ws.trim_end_matches('/');
    if norm == ws || ws.starts_with(&format!("{norm}/")) {
        return Err(format!("{norm} is the workspace or holds it"));
    }
    if let Some(rel) = norm.strip_prefix(&format!("{ws}/")) {
        return Ok(Place::Workspace(files::relative(rel)?));
    }
    Ok(Place::Env(norm))
}

/// A cache's short name: its preset, or its first path.
fn cache_name(c: &ir::DependencyCache) -> String {
    match c.origin.rsplit_once('/') {
        Some((_, name)) => name.split('@').next().unwrap_or(name).to_string(),
        None => c.paths.first().cloned().unwrap_or_default(),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_keep_out_of_the_root_and_the_workspace() {
        let ws = "/workspace";
        assert_eq!(
            place("node_modules", ws),
            Ok(Place::Workspace("node_modules".into()))
        );
        assert_eq!(
            place("/workspace/target/", ws),
            Ok(Place::Workspace("target".into()))
        );
        assert_eq!(
            place("/root//.cargo/./registry", ws),
            Ok(Place::Env("/root/.cargo/registry".into()))
        );
        for bad in ["/", "//", "/workspace", "/workspace/", "/w/../etc", "../x"] {
            assert!(place(bad, ws).is_err(), "{bad}");
        }
        assert!(place("/", "/home/me/work").is_err());
        assert!(place("/home", "/home/me/work").is_err());
        assert_eq!(
            place("/home/me/.cache", "/home/me/work"),
            Ok(Place::Env("/home/me/.cache".into()))
        );
    }
}
