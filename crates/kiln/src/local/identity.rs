//! `kiln local run --identity`: where the OIDC tokens of steps granted
//! `identity:` come from locally (docs/design/secrets.md, phase S6). There
//! is no server to sign them, and a laptop shouldn't get a production
//! identity by default, so each grant a run needs must be named: a command
//! that prints a token, such as `gcloud auth print-identity-token`, run
//! again before the last one expires, or a file, read again each time.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kiln_pipeline::ir;
use secrecy::ExposeSecret;

use super::secrets::{Source, read_source};
use crate::Result;

/// One `--identity NAME=SOURCE`.
#[derive(Clone, Debug)]
pub(crate) struct IdentityArg {
    name: String,
    source: Source,
}

/// Parses `NAME=cmd:COMMAND` or `NAME=file:PATH`. NAME is the grant's name
/// in `identity:`, `token` when the pipeline gives none.
pub(crate) fn parse(s: &str) -> std::result::Result<IdentityArg, String> {
    const FORMS: &str = "NAME=cmd:COMMAND or NAME=file:PATH";
    let (name, source) = s.split_once('=').ok_or_else(|| {
        format!("expected {FORMS}, such as token=cmd:'gcloud auth print-identity-token'")
    })?;
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "{name:?} isn't a grant name: the name in identity:, token by default"
        ));
    }
    let source = if let Some(cmd) = source.strip_prefix("cmd:") {
        Source::Cmd(cmd.to_string())
    } else if let Some(path) = source.strip_prefix("file:") {
        Source::File(path.into())
    } else {
        return Err(format!(
            "say where {name}'s token comes from: {FORMS}; it is read again before it expires"
        ));
    };
    if matches!(&source, Source::Cmd(c) if c.is_empty())
        || matches!(&source, Source::File(p) if p.as_os_str().is_empty())
    {
        return Err(format!("{name}: the source is empty; expected {FORMS}"));
    }
    Ok(IdentityArg {
        name: name.to_string(),
        source,
    })
}

/// The token sources for the `granted` grants, or why the run can't have
/// them. `None` when nothing is granted.
pub(crate) fn resolve(
    args: &[IdentityArg],
    granted: &BTreeSet<String>,
) -> Result<Option<LocalIdentities>> {
    let mut given: BTreeMap<String, Source> = BTreeMap::new();
    for a in args {
        if given.insert(a.name.clone(), a.source.clone()).is_some() {
            return Err(anyhow::anyhow!(
                "kiln local run: --identity {} is given twice",
                a.name
            ));
        }
    }
    for name in given.keys().filter(|n| !granted.contains(*n)) {
        eprintln!("kiln: --identity {name} isn't granted to any step that runs; ignored");
    }
    let missing: Vec<&str> = granted
        .iter()
        .filter(|n| !given.contains_key(*n))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(anyhow::anyhow!(
            "kiln local run: steps are granted identity {}, and nothing signs OIDC tokens locally: \
             say where each comes from, such as --identity {}=cmd:'gcloud auth print-identity-token'",
            missing.join(", "),
            missing[0]
        ));
    }
    if granted.is_empty() {
        return Ok(None);
    }
    given.retain(|n, _| granted.contains(n));
    Ok(Some(LocalIdentities(given)))
}

/// Tokens from the sources `--identity` names.
pub(crate) struct LocalIdentities(BTreeMap<String, Source>);

impl kiln_engine::Identities for LocalIdentities {
    fn token(
        &self,
        _job: &str,
        _step: usize,
        grant: &ir::StepIdentity,
    ) -> std::result::Result<kiln_engine::Token, String> {
        let source = self
            .0
            .get(&grant.name)
            .ok_or_else(|| format!("no --identity {}", grant.name))?;
        let value = read_source("--identity", &grant.name, source).map_err(|e| e.to_string())?;
        let token = value.expose_secret().trim();
        if let Some(why) = kiln_engine::unmaskable(token) {
            return Err(format!("its token can't be used: {why}"));
        }
        // This machine's clock against the token's exp: both are the
        // user's here.
        let expires_in =
            expiry(token).map(|at| at.duration_since(SystemTime::now()).unwrap_or_default());
        Ok(kiln_engine::Token {
            value: token.to_string().into(),
            expires_in,
        })
    }
}

/// A JWT's `exp`, read without checking its signature: only to know when
/// to fetch it again. `None` for anything else.
fn expiry(token: &str) -> Option<SystemTime> {
    let payload = token.split('.').nth(1)?;
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?)
            .ok()?;
    let exp = u64::try_from(claims.get("exp")?.as_i64()?).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(exp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_and_files_only() {
        let a = parse("aws=cmd:gcloud auth print-identity-token").unwrap();
        assert_eq!(a.name, "aws");
        assert!(matches!(a.source, Source::Cmd(c) if c == "gcloud auth print-identity-token"));
        assert!(matches!(
            parse("token=file:/tmp/t").unwrap().source,
            Source::File(_)
        ));
        for bad in [
            "token",
            "token=env:X",
            "token=abc",
            "a-b=cmd:x",
            "token=cmd:",
            "=cmd:x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_granted_name_needs_a_source() {
        let granted: BTreeSet<String> = ["token".to_string(), "vault".to_string()].into();
        let args = [parse("token=cmd:echo x").unwrap()];
        let err = resolve(&args, &granted).err().unwrap().to_string();
        assert!(
            err.contains("identity vault") && err.contains("--identity vault="),
            "{err}"
        );
        assert!(resolve(&[], &BTreeSet::new()).unwrap().is_none());
        let twice = [parse("token=cmd:a").unwrap(), parse("token=cmd:b").unwrap()];
        assert!(resolve(&twice, &granted).is_err());
    }

    #[test]
    fn a_jwts_expiry_is_read_and_anything_else_has_none() {
        let claims = URL_SAFE_NO_PAD.encode(br#"{"exp":1900000000,"sub":"x"}"#);
        let at = expiry(&format!("eyJhbGciOiJSUzI1NiJ9.{claims}.sig")).unwrap();
        assert_eq!(
            at,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_900_000_000)
        );
        assert!(expiry("not-a-jwt-but-long-enough").is_none());
    }

    #[test]
    fn a_command_is_run_again_for_each_token() {
        let dir = std::env::temp_dir().join(format!("kiln-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let counter = dir.join("n");
        let cmd = format!(
            "n=$(cat {0} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {0}; echo token-number-$n",
            counter.display()
        );
        let granted: BTreeSet<String> = ["token".to_string()].into();
        let ids = resolve(&[parse(&format!("token=cmd:{cmd}")).unwrap()], &granted)
            .unwrap()
            .unwrap();
        let grant = ir::StepIdentity {
            name: "token".into(),
            audience: "x".into(),
            ..Default::default()
        };
        use kiln_engine::Identities as _;
        let first = ids.token("j", 0, &grant).unwrap();
        let second = ids.token("j", 0, &grant).unwrap();
        assert_eq!(first.value.expose_secret(), "token-number-1");
        assert_eq!(second.value.expose_secret(), "token-number-2");
        assert!(first.expires_in.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
