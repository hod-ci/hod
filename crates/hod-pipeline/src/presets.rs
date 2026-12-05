//! Dependency-cache presets (pipeline-format.md, section 7): small data
//! files a job names in `cache: [rust]`. They are built into Hod until
//! components are published as OCI artifacts; the YAML stays the same.

use yaml_rust2::{Yaml, YamlLoader};

use crate::ir;

/// The built-in presets: name and file.
const BUILTIN: &[(&str, &str)] = &[
    ("go", include_str!("../presets/cache/go.yaml")),
    ("npm", include_str!("../presets/cache/npm.yaml")),
    ("pip", include_str!("../presets/cache/pip.yaml")),
    ("rust", include_str!("../presets/cache/rust.yaml")),
];

/// The names of the built-in cache presets.
pub fn cache_presets() -> Vec<&'static str> {
    BUILTIN.iter().map(|(n, _)| *n).collect()
}

/// The cache preset `name`, expanded, with its origin.
pub fn cache_preset(name: &str) -> Option<ir::DependencyCache> {
    let (_, src) = BUILTIN.iter().find(|(n, _)| *n == name)?;
    let parsed = parse(src).unwrap_or_else(|e| panic!("built-in cache preset {name}: {e}"));
    Some(ir::DependencyCache {
        origin: format!("hod/presets/cache/{name}@builtin"),
        ..parsed
    })
}

fn parse(src: &str) -> Result<ir::DependencyCache, String> {
    let docs = YamlLoader::load_from_str(src).map_err(|e| e.to_string())?;
    let doc = docs.first().ok_or("empty")?;
    let list = |key: &str| -> Result<Vec<String>, String> {
        match &doc[key] {
            Yaml::Array(items) => items
                .iter()
                .map(|i| {
                    i.as_str()
                        .map(str::to_string)
                        .ok_or(format!("{key}: not a string"))
                })
                .collect(),
            _ => Err(format!("{key} must be a list")),
        }
    };
    let c = ir::DependencyCache {
        paths: list("paths")?,
        key_files: list("key_files")?,
        ..Default::default()
    };
    for p in &c.paths {
        check_path(p)?;
    }
    for k in &c.key_files {
        check_key_file(k)?;
    }
    Ok(c)
}

/// Checks a dependency-cache path as written. Paths are expanded in the
/// job's shell, so only plain variables may appear: `$VAR`, `${VAR}` and
/// `${VAR:-default}` (nested), and a leading `~/`. Nothing a shell would
/// run or unquote: no quotes, backslashes, backticks, `$(` or newlines.
pub fn check_path(p: &str) -> Result<(), String> {
    if p.is_empty() {
        return Err("a path is empty".into());
    }
    if let Some(c) = p
        .chars()
        .find(|c| matches!(c, '"' | '\'' | '`' | '\\' | '\n' | '\r'))
    {
        return Err(format!("path {p:?} contains {c:?}"));
    }
    if p.find('~').is_some_and(|i| i > 0)
        || (p.starts_with('~') && p != "~" && !p.starts_with("~/"))
    {
        return Err(format!(
            "path {p:?}: ~ only works as a leading ~/; use $HOME"
        ));
    }
    let rest = vars(p).map_err(|e| format!("path {p:?}: {e}"))?;
    if rest.split('/').any(|seg| seg == "..") {
        return Err(format!("path {p:?} has a .. segment"));
    }
    let bare = p.trim_end_matches('/');
    if bare.is_empty() || bare == "." || bare == "~" || bare == "$HOME" || bare == "${HOME}" {
        return Err(format!("path {p:?} is the whole root, home or workspace"));
    }
    Ok(())
}

/// Checks `$` uses in `s`; returns `s` with them taken out, for the
/// segment checks.
fn vars(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' {
            let end = s[i..].find('$').map_or(s.len(), |n| i + n);
            out.push_str(&s[i..end]);
            i = end;
            continue;
        }
        i += 1;
        if i < b.len() && b[i] == b'{' {
            // ${NAME} or ${NAME:-default}, with nested ${...} in the default.
            let start = i + 1;
            let mut depth = 1;
            let mut j = start;
            while j < b.len() && depth > 0 {
                match b[j] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth > 0 {
                return Err("an unclosed ${".into());
            }
            let inner = &s[start..j - 1];
            let (name, default) = match inner.split_once(":-") {
                Some((n, d)) => (n, Some(d)),
                None => (inner, None),
            };
            if !ident(name) {
                return Err(format!("${{{inner}}} is not ${{VAR}} or ${{VAR:-default}}"));
            }
            if let Some(d) = default {
                out.push_str(&vars(d)?);
            }
            i = j;
        } else {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if !ident(&s[start..i]) {
                return Err("$ must start $VAR or ${VAR}".into());
            }
        }
    }
    Ok(out)
}

fn ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Checks a `key_files` glob: relative to the workspace, without `..`.
pub fn check_key_file(k: &str) -> Result<(), String> {
    if k.is_empty() {
        return Err("a key file pattern is empty".into());
    }
    if k.starts_with('/') || k.starts_with('~') || k.contains('$') {
        return Err(format!(
            "key file pattern {k:?} must be relative to the workspace"
        ));
    }
    if k.split('/').any(|seg| seg == "..") {
        return Err(format!("key file pattern {k:?} has a .. segment"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vars_takes_out_only_the_vars() {
        assert_eq!(vars("é/${X:-ü}/$Y/.cache").unwrap(), "é/ü//.cache");
        assert!(vars("${X").is_err());
        assert!(vars("$-").is_err());
    }

    #[test]
    fn every_builtin_preset_parses() {
        for name in cache_presets() {
            let c = cache_preset(name).unwrap();
            assert!(!c.paths.is_empty() && !c.key_files.is_empty(), "{name}");
            assert_eq!(c.origin, format!("hod/presets/cache/{name}@builtin"));
        }
        let rust = cache_preset("rust").unwrap();
        assert!(rust.paths.iter().all(|p| !p.contains("target")));
        assert!(cache_preset("maven").is_none());
    }

    #[test]
    fn paths_allow_only_plain_variables() {
        for ok in [
            "é/x",
            "~/.npm",
            "$HOME/.cache/x",
            "${CARGO_HOME:-$HOME/.cargo}/registry",
            "${A:-${B:-$HOME/x}}/y",
            "node_modules",
            "target/debug/deps",
            "/opt/cache",
        ] {
            assert_eq!(check_path(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "/",
            ".",
            "~",
            "$HOME",
            "${HOME}/",
            "~root/x",
            "$(id)/x",
            "`id`",
            "a\"b",
            "a'b",
            "a\\b",
            "x\nrm",
            "é~",
            "${A",
            "${A;x}",
            "${1}",
            "$-",
            "../up",
            "a/../../b",
            "${A:-..}/x",
            "${M2:-~/.m2}",
        ] {
            assert!(check_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn key_files_stay_in_the_workspace() {
        assert_eq!(check_key_file("**/Cargo.lock"), Ok(()));
        for bad in ["", "/etc/passwd", "~/.x", "$HOME/x", "../x"] {
            assert!(check_key_file(bad).is_err(), "{bad:?}");
        }
    }
}
