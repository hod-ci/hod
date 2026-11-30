//! The servers `kiln login` saved, in `hosts.yaml` (design/cli.md,
//! phase A; design/auth.md, section 6): one entry per server URL with its
//! current org, a personal `kiln_pat_` token for each org logged in to (a
//! token works in one org, as Buildkite's CLI keeps them), a token for
//! every org (the admin token, or one pasted with `--with-token`), and the
//! current server, the one used when neither `--server` nor `KILN_SERVER`
//! names one. Like gh's `hosts.yml`, the token is in the file (mode 0600),
//! not in an OS keyring.
//!
//! The file lives in `$KILN_CONFIG_DIR`, else `$XDG_CONFIG_HOME/kiln`, else
//! `~/.config/kiln`, on every OS, as gh does.

use anyhow::Context as _;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

use crate::Result;

/// The file's name in the config directory.
const FILE: &str = "hosts.yaml";

/// A saved server.
#[derive(Debug, Clone, Default)]
pub(crate) struct Host {
    /// A token for every org: the admin token, or one pasted in.
    pub(crate) token: Option<SecretString>,
    /// The current org on the server: the last one logged in to.
    pub(crate) org: Option<String>,
    /// Personal tokens, by the org they work in.
    pub(crate) orgs: BTreeMap<String, OrgToken>,
    /// A CA certificate to trust for it, from `kiln login --ca-cert`.
    pub(crate) ca_cert: Option<PathBuf>,
    /// Plain http to another machine allowed, from `kiln login
    /// --insecure-http`.
    pub(crate) insecure_http: bool,
}

/// A personal token `kiln login` saved for one org.
#[derive(Debug, Clone)]
pub(crate) struct OrgToken {
    /// The `kiln_pat_` token.
    pub(crate) token: SecretString,
    /// Its ID, to revoke it on `kiln logout`.
    pub(crate) id: Option<String>,
    /// When it stops working (RFC 3339).
    pub(crate) expires_at: Option<String>,
}

impl Host {
    /// The token for `org`: its own personal token, else the token for
    /// every org.
    pub(crate) fn token_for(&self, org: Option<&str>) -> Option<(SecretString, Option<&OrgToken>)> {
        if let Some(t) = org.and_then(|o| self.orgs.get(o)) {
            return Some((t.token.clone(), Some(t)));
        }
        self.token.clone().map(|t| (t, None))
    }
}

/// What `hosts.yaml` holds.
#[derive(Debug, Clone, Default)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) struct Hosts {
    /// The server used when no flag or variable names one.
    pub(crate) current: Option<String>,
    /// Saved servers, by URL (without a trailing slash).
    pub(crate) hosts: BTreeMap<String, Host>,
}

/// The config directory, or `None` without a home directory.
pub(crate) fn dir() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(d) = var("KILN_CONFIG_DIR") {
        return Some(d.into());
    }
    if let Some(d) = var("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(d).join("kiln"));
    }
    Some(PathBuf::from(var("HOME")?).join(".config").join("kiln"))
}

/// The path of `hosts.yaml`.
pub(crate) fn path() -> Result<PathBuf> {
    Ok(dir()
        .ok_or_else(|| anyhow::anyhow!("no config directory: set HOME or KILN_CONFIG_DIR"))?
        .join(FILE))
}

impl Hosts {
    /// The saved servers; empty when there's no file or no home directory.
    /// A file that can't be read or parsed is an error that names it and
    /// says how to recover.
    pub(crate) fn load() -> Result<Hosts> {
        let Some(dir) = dir() else {
            return Ok(Hosts::default());
        };
        Hosts::load_from(&dir.join(FILE)).map_err(|e| {
            anyhow::anyhow!("{e}\n  fix the file, or delete it and run kiln login again")
        })
    }

    fn load_from(path: &Path) -> Result<Hosts> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Hosts::default()),
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", path.display())),
        };
        Hosts::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> std::result::Result<Hosts, String> {
        let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
        let Some(doc) = docs.first() else {
            return Ok(Hosts::default());
        };
        let mut hosts = Hosts {
            current: doc["current"].as_str().map(String::from),
            ..Default::default()
        };
        if let Some(map) = doc["hosts"].as_hash() {
            for (url, h) in map {
                let url = url.as_str().ok_or("hosts: a key isn't a URL")?;
                let mut orgs = BTreeMap::new();
                if let Some(o) = h["orgs"].as_hash() {
                    for (org, t) in o {
                        let org = org.as_str().ok_or("hosts: an org isn't a name")?;
                        let token = t["token"]
                            .as_str()
                            .ok_or_else(|| format!("hosts: {url}: org {org} has no token"))?;
                        orgs.insert(
                            org.to_string(),
                            OrgToken {
                                token: token.into(),
                                id: t["id"].as_str().map(String::from),
                                expires_at: t["expires_at"].as_str().map(String::from),
                            },
                        );
                    }
                }
                let token = h["token"].as_str().map(SecretString::from);
                if token.is_none() && orgs.is_empty() {
                    return Err(format!("hosts: {url} has no token"));
                }
                hosts.hosts.insert(
                    url.to_string(),
                    Host {
                        token,
                        org: h["org"].as_str().map(String::from),
                        orgs,
                        ca_cert: h["ca_cert"].as_str().map(PathBuf::from),
                        insecure_http: h["insecure_http"].as_bool().unwrap_or(false),
                    },
                );
            }
        }
        Ok(hosts)
    }

    fn render(&self) -> String {
        let s = |v: &str| Yaml::String(v.to_string());
        let mut hosts = yaml_rust2::yaml::Hash::new();
        for (url, h) in &self.hosts {
            let mut entry = yaml_rust2::yaml::Hash::new();
            if let Some(t) = &h.token {
                entry.insert(s("token"), s(t.expose_secret()));
            }
            if let Some(org) = &h.org {
                entry.insert(s("org"), s(org));
            }
            if !h.orgs.is_empty() {
                let mut orgs = yaml_rust2::yaml::Hash::new();
                for (org, t) in &h.orgs {
                    let mut o = yaml_rust2::yaml::Hash::new();
                    o.insert(s("token"), s(t.token.expose_secret()));
                    if let Some(id) = &t.id {
                        o.insert(s("id"), s(id));
                    }
                    if let Some(e) = &t.expires_at {
                        o.insert(s("expires_at"), s(e));
                    }
                    orgs.insert(s(org), Yaml::Hash(o));
                }
                entry.insert(s("orgs"), Yaml::Hash(orgs));
            }
            if let Some(ca) = &h.ca_cert {
                entry.insert(s("ca_cert"), s(&ca.to_string_lossy()));
            }
            if h.insecure_http {
                entry.insert(s("insecure_http"), Yaml::Boolean(true));
            }
            hosts.insert(s(url), Yaml::Hash(entry));
        }
        let mut doc = yaml_rust2::yaml::Hash::new();
        if let Some(c) = &self.current {
            doc.insert(s("current"), s(c));
        }
        doc.insert(s("hosts"), Yaml::Hash(hosts));
        let mut out = String::from("# Written by kiln login and kiln logout.\n");
        let mut body = String::new();
        YamlEmitter::new(&mut body)
            .dump(&Yaml::Hash(doc))
            .expect("emitting to a String doesn't fail");
        out.push_str(body.strip_prefix("---\n").unwrap_or(&body));
        out.push('\n');
        out
    }

    /// Writes the file, readable only by its owner: it holds tokens. It is
    /// written whole to a temporary file first, so a crash never leaves
    /// half of it.
    pub(crate) fn save(&self) -> Result<PathBuf> {
        let path = path()?;
        self.save_to(&path)?;
        Ok(path)
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("hosts.yaml has no directory"))?;
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        let tmp = dir.join(format!(".{FILE}.{}", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            let mut f = opts.open(&tmp)?;
            f.write_all(self.render().as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)
        };
        write().map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            anyhow::anyhow!("{}: {e}", path.display())
        })
    }
}

/// For tests only: a secret's `==` isn't constant-time.
#[cfg(test)]
impl PartialEq for OrgToken {
    fn eq(&self, other: &OrgToken) -> bool {
        self.token.expose_secret() == other.token.expose_secret()
            && self.id == other.id
            && self.expires_at == other.expires_at
    }
}

/// For tests only: a secret's `==` isn't constant-time.
#[cfg(test)]
impl PartialEq for Host {
    fn eq(&self, other: &Host) -> bool {
        self.token.as_ref().map(ExposeSecret::expose_secret)
            == other.token.as_ref().map(ExposeSecret::expose_secret)
            && self.org == other.org
            && self.orgs == other.orgs
            && self.ca_cert == other.ca_cert
            && self.insecure_http == other.insecure_http
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut h = Hosts {
            current: Some("https://ci.example.com".into()),
            ..Default::default()
        };
        h.hosts.insert(
            "https://ci.example.com".into(),
            Host {
                token: Some("t0k3n".into()),
                org: Some("acme".into()),
                orgs: BTreeMap::from([(
                    "acme".into(),
                    OrgToken {
                        token: "kiln_pat_x".into(),
                        id: Some("0190".into()),
                        expires_at: Some("2026-12-30T00:00:00Z".into()),
                    },
                )]),
                ca_cert: Some("/etc/ca.pem".into()),
                insecure_http: false,
            },
        );
        h.hosts.insert(
            "http://10.0.0.5:8080".into(),
            Host {
                token: Some("other".into()),
                insecure_http: true,
                ..Default::default()
            },
        );
        let text = h.render();
        assert_eq!(Hosts::parse(&text).unwrap(), h, "{text}");
        assert!(
            text.contains("current: \"https://ci.example.com\""),
            "{text}"
        );
    }

    #[test]
    fn org_tokens_come_first() {
        let h = Hosts::parse(
            "hosts:\n  https://x:\n    org: acme\n    orgs:\n      acme: {token: kiln_pat_a}\n      beta: {token: kiln_pat_b}\n",
        )
        .unwrap();
        let h = &h.hosts["https://x"];
        let t = |org| h.token_for(org).map(|(t, _)| t.expose_secret().to_string());
        assert_eq!(t(Some("beta")).as_deref(), Some("kiln_pat_b"));
        assert_eq!(t(Some("other")), None);
        // An old file's token, for every org.
        let old = Hosts::parse("hosts:\n  https://x: {token: admin, org: acme}\n").unwrap();
        let old = &old.hosts["https://x"];
        assert_eq!(
            old.token_for(Some("beta"))
                .map(|(t, _)| t.expose_secret().to_string())
                .as_deref(),
            Some("admin")
        );
    }

    #[test]
    fn empty_and_bad_files() {
        assert_eq!(Hosts::parse("").unwrap(), Hosts::default());
        assert!(Hosts::parse("hosts:\n  https://x: {org: a}\n").is_err());
        assert!(Hosts::parse("hosts: [").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn saves_privately() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kiln-config-{}", std::process::id()));
        let path = dir.join("sub").join(FILE);
        let mut h = Hosts::default();
        h.hosts.insert(
            "https://x.test".into(),
            Host {
                token: Some("secret".into()),
                ..Default::default()
            },
        );
        h.save_to(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(Hosts::load_from(&path).unwrap(), h);
        assert_eq!(
            Hosts::load_from(&dir.join("missing.yaml")).unwrap(),
            Hosts::default()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
