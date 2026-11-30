//! `kiln local run --secret`: where each secret a run needs comes from
//! (docs/design/secrets.md, phase S1). Only what is named is read: no
//! default secrets file, and never the user's forge token.

use anyhow::Context as _;
use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use secrecy::{ExposeSecret, SecretString};

use crate::Result;

/// One `--secret NAME=SOURCE`.
#[derive(Clone, Debug)]
pub(crate) struct SecretArg {
    name: String,
    source: Source,
}

#[derive(Clone, Debug)]
pub(crate) enum Source {
    /// An environment variable of `kiln local run`, exactly as set.
    Env(String),
    /// A file's contents, exactly: SSH keys need their last newline.
    File(PathBuf),
    /// What a shell command prints, without one trailing newline.
    Cmd(String),
}

/// Parses `NAME=env:VAR`, `NAME=file:PATH` or `NAME=cmd:COMMAND`.
pub(crate) fn parse(s: &str) -> std::result::Result<SecretArg, String> {
    const FORMS: &str = "NAME=env:VAR, NAME=file:PATH or NAME=cmd:COMMAND";
    let (name, source) = s
        .split_once('=')
        .ok_or_else(|| format!("expected {FORMS}"))?;
    if !is_name(name) {
        return Err(format!(
            "{name:?} isn't a secret name: letters, digits and _, such as NPM_TOKEN"
        ));
    }
    let source = if let Some(var) = source.strip_prefix("env:") {
        Source::Env(var.to_string())
    } else if let Some(path) = source.strip_prefix("file:") {
        Source::File(PathBuf::from(path))
    } else if let Some(cmd) = source.strip_prefix("cmd:") {
        Source::Cmd(cmd.to_string())
    } else {
        return Err(format!(
            "say where {name} comes from: {FORMS}. A value itself can't be given here, \
             where shell history and ps would show it"
        ));
    };
    if matches!(&source, Source::Env(v) | Source::Cmd(v) if v.is_empty())
        || matches!(&source, Source::File(p) if p.as_os_str().is_empty())
    {
        return Err(format!("{name}: the source is empty; expected {FORMS}"));
    }
    Ok(SecretArg {
        name: name.to_string(),
        source,
    })
}

/// The variables `args` read values from (`env:`), whatever was granted:
/// host steps must not inherit them.
pub(crate) fn env_sources(args: &[SecretArg]) -> Vec<String> {
    args.iter()
        .filter_map(|a| match &a.source {
            Source::Env(var) => Some(var.clone()),
            _ => None,
        })
        .collect()
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The values of the `granted` secrets: from `args`, else asked for on a
/// terminal. A `--secret` nothing is granted is reported and not read.
pub(crate) fn resolve(
    args: &[SecretArg],
    granted: &BTreeSet<String>,
    interactive: bool,
) -> Result<BTreeMap<String, SecretString>> {
    let mut given: BTreeMap<&str, &Source> = BTreeMap::new();
    for a in args {
        if given.insert(&a.name, &a.source).is_some() {
            return Err(anyhow::anyhow!(
                "kiln local run: --secret {} is given twice",
                a.name
            ));
        }
    }
    for name in given.keys().filter(|n| !granted.contains(**n)) {
        eprintln!("kiln: --secret {name} isn't granted to any step that runs; ignored");
    }
    let mut out = BTreeMap::new();
    let mut missing = Vec::new();
    for name in granted {
        let value = match given.get(name.as_str()) {
            Some(source) => read(name, source)?,
            None if interactive => prompt(name)?,
            None => {
                missing.push(name.as_str());
                continue;
            }
        };
        if let Some(why) = kiln_engine::unmaskable(value.expose_secret()) {
            return Err(anyhow::anyhow!(
                "kiln local run: secret {name} can't be used: {why}"
            ));
        }
        out.insert(name.clone(), value);
    }
    if !missing.is_empty() {
        return Err(anyhow::anyhow!(
            "kiln local run: no value for {}: say where each comes from, such as --secret {0}=env:{0}",
            missing.join(", ")
        ));
    }
    Ok(out)
}

fn read(name: &str, source: &Source) -> Result<SecretString> {
    read_source("--secret", name, source)
}

/// What `source` gives, for `flag NAME` (`--secret` or `--identity`) in
/// error messages.
pub(crate) fn read_source(flag: &str, name: &str, source: &Source) -> Result<SecretString> {
    let value = match source {
        Source::Env(var) => std::env::var(var)
            .map_err(|e| match e {
                std::env::VarError::NotPresent => {
                    format!("kiln local run: {flag} {name}: {var} isn't set")
                }
                std::env::VarError::NotUnicode(_) => {
                    format!("kiln local run: {flag} {name}: {var} isn't UTF-8")
                }
            })
            .map_err(anyhow::Error::msg)?,
        Source::File(path) => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("kiln local run: {flag} {name}: {}", path.display()))?;
            String::from_utf8(bytes)
                .map_err(|_| {
                    format!(
                        "kiln local run: {flag} {name}: {} isn't UTF-8 text",
                        path.display()
                    )
                })
                .map_err(anyhow::Error::msg)?
        }
        Source::Cmd(cmd) => {
            // stdin and stderr stay the user's, for tools that ask.
            let out = Command::new("sh")
                .args(["-c", cmd])
                .stdin(Stdio::inherit())
                .stderr(Stdio::inherit())
                .output()
                .with_context(|| format!("kiln local run: {flag} {name}: running sh"))?;
            if !out.status.success() {
                return Err(anyhow::anyhow!(
                    "kiln local run: {flag} {name}: the command failed ({})",
                    out.status
                ));
            }
            let mut s = String::from_utf8(out.stdout)
                .map_err(|_| {
                    format!("kiln local run: {flag} {name}: the command's output isn't UTF-8")
                })
                .map_err(anyhow::Error::msg)?;
            if s.ends_with('\n') {
                s.pop();
                if s.ends_with('\r') {
                    s.pop();
                }
            }
            s
        }
    };
    Ok(value.into())
}

fn prompt(name: &str) -> Result<SecretString> {
    // interactive() checks stdin and stdout; the prompt is on stderr.
    if !std::io::stderr().is_terminal() {
        return Err(anyhow::anyhow!(
            "kiln local run: no value for {name}: pass --secret {name}=env:{name}"
        ));
    }
    let value = dialoguer::Password::new()
        .with_prompt(format!("Secret {name}"))
        .interact()?;
    Ok(value.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_sources() {
        assert!(matches!(parse("A=env:B").unwrap().source, Source::Env(v) if v == "B"));
        assert!(
            matches!(parse("A=file:/x=y").unwrap().source, Source::File(p) if p.as_os_str() == "/x=y")
        );
        assert!(
            matches!(parse("A=cmd:gh auth token").unwrap().source, Source::Cmd(c) if c == "gh auth token")
        );
    }

    #[test]
    fn refuses_values_and_bad_names() {
        assert!(
            parse("A=hunter2")
                .unwrap_err()
                .contains("A value itself can't be given")
        );
        assert!(parse("A").unwrap_err().contains("expected NAME=env:VAR"));
        assert!(
            parse("a-b=env:X")
                .unwrap_err()
                .contains("isn't a secret name")
        );
        assert!(parse("A=env:").unwrap_err().contains("the source is empty"));
    }

    #[test]
    fn cmd_drops_one_trailing_newline_and_file_keeps_it() {
        let v = read("A", &Source::Cmd("printf 'tok\\n\\n'".into())).unwrap();
        assert_eq!(v.expose_secret(), "tok\n");
        let dir = std::env::temp_dir().join(format!("kiln-secret-{}", std::process::id()));
        std::fs::write(&dir, "key\n").unwrap();
        let v = read("A", &Source::File(dir.clone())).unwrap();
        let _ = std::fs::remove_file(&dir);
        assert_eq!(v.expose_secret(), "key\n");
    }

    #[test]
    fn unused_secrets_are_not_read_and_missing_ones_are_named() {
        let args = [
            parse("USED=cmd:echo used-value").unwrap(),
            parse("UNUSED=cmd:exit 1").unwrap(),
        ];
        let granted: BTreeSet<String> = ["USED".to_string()].into();
        let got = resolve(&args, &granted, false).unwrap();
        assert_eq!(got["USED"].expose_secret(), "used-value");
        assert!(!got.contains_key("UNUSED"));

        let granted: BTreeSet<String> = ["USED".into(), "B_KEY".into(), "A_KEY".into()].into();
        let err = resolve(&args, &granted, false).unwrap_err().to_string();
        assert!(err.contains("no value for A_KEY, B_KEY"), "{err}");
    }

    #[test]
    fn short_values_are_refused() {
        let granted: BTreeSet<String> = ["A".to_string()].into();
        let err = resolve(&[parse("A=cmd:echo ' hunter2 '").unwrap()], &granted, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("secret A can't be used: it is 7 bytes; values under 8"),
            "{err}"
        );
        let err = resolve(&[parse("A=cmd:echo ' '").unwrap()], &granted, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("secret A can't be used: it is empty"), "{err}");
        let err = resolve(
            &[parse("A=cmd:printf 'abc\\ndef\\nghi'").unwrap()],
            &granted,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("none of its lines is 4 bytes"), "{err}");
        assert!(resolve(&[parse("A=cmd:echo hunter22").unwrap()], &granted, false).is_ok());
    }
}
