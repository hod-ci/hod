//! Which names block mode allows: the job's `allow:` and its components'
//! `network:` lists, with presets expanded.

use std::collections::BTreeSet;

/// Presets: names for the hosts a common tool reaches (`preset:npm`).
pub const PRESETS: &[(&str, &[&str])] = &[
    ("npm", &["registry.npmjs.org", "registry.yarnpkg.com"]),
    ("pypi", &["pypi.org", "files.pythonhosted.org"]),
    (
        "crates",
        &["crates.io", "index.crates.io", "static.crates.io"],
    ),
    (
        "go",
        &[
            "proxy.golang.org",
            "sum.golang.org",
            "go.dev",
            "dl.google.com",
        ],
    ),
    (
        "docker-hub",
        &[
            "registry-1.docker.io",
            "auth.docker.io",
            "production.cloudflare.docker.com",
        ],
    ),
    (
        "github",
        &[
            "github.com",
            "api.github.com",
            "codeload.github.com",
            "objects.githubusercontent.com",
            "raw.githubusercontent.com",
            "release-assets.githubusercontent.com",
        ],
    ),
    ("ghcr", &["ghcr.io", "pkg-containers.githubusercontent.com"]),
];

/// Public DNS-over-HTTPS resolvers: allowing one lets a job resolve, and
/// so smuggle data in, names the guard never sees.
pub const DOH: &[&str] = &[
    "dns.google",
    "cloudflare-dns.com",
    "mozilla.cloudflare-dns.com",
    "dns.quad9.net",
    "doh.opendns.com",
    "dns.nextdns.io",
    "doh.cleanbrowsing.org",
];

/// The names block mode allows.
#[derive(Debug, Default)]
pub struct Allow {
    exact: BTreeSet<String>,
    /// `*.example.com` as `.example.com`: subdomains, not the apex.
    suffixes: BTreeSet<String>,
}

impl Allow {
    /// From the entries as written: names, `*.<domain>` and
    /// `preset:<name>`. A malformed entry is an error.
    pub fn parse<'a>(entries: impl IntoIterator<Item = &'a str>) -> Result<Allow, String> {
        let mut a = Allow::default();
        for e in entries {
            let e = e.trim().trim_end_matches('.').to_ascii_lowercase();
            if let Some(p) = e.strip_prefix("preset:") {
                let Some((_, names)) = PRESETS.iter().find(|(n, _)| *n == p) else {
                    let known: Vec<&str> = PRESETS.iter().map(|(n, _)| *n).collect();
                    return Err(format!(
                        "allow: preset:{p} isn't a preset; there are {}",
                        known.join(", ")
                    ));
                };
                a.exact.extend(names.iter().map(|n| (*n).to_string()));
                continue;
            }
            let (suffix, name) = match e.strip_prefix("*.") {
                Some(rest) => (true, rest),
                None => (false, e.as_str()),
            };
            if !valid_name(name) {
                return Err(format!(
                    "allow: {e:?} isn't a host name: write a name such as registry.npmjs.org, *.example.com for its subdomains, or preset:<name>"
                ));
            }
            if suffix {
                a.suffixes.insert(format!(".{name}"));
            } else {
                a.exact.insert(name.to_string());
            }
        }
        Ok(a)
    }

    /// Whether `name` is allowed.
    pub fn allows(&self, name: &str) -> bool {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        self.exact.contains(&name) || self.suffixes.iter().any(|s| name.ends_with(s.as_str()))
    }

    /// The DoH resolvers it allows, for a warning.
    pub fn doh(&self) -> Vec<&'static str> {
        DOH.iter().copied().filter(|d| self.allows(d)).collect()
    }
}

/// Letters, digits, `-` and `_` in dot-separated labels.
fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 253
        && n.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_wildcards_and_presets() {
        let a = Allow::parse(["Example.com", "*.cdn.test", "preset:npm"]).unwrap();
        assert!(a.allows("example.com") && a.allows("EXAMPLE.com."));
        assert!(
            !a.allows("sub.example.com"),
            "an exact name allows only itself"
        );
        assert!(a.allows("a.cdn.test") && a.allows("a.b.cdn.test"));
        assert!(!a.allows("cdn.test"), "*. is for subdomains, not the apex");
        assert!(!a.allows("evilcdn.test"));
        assert!(a.allows("registry.npmjs.org"));
        assert!(a.doh().is_empty());
        assert_eq!(Allow::parse(["dns.google"]).unwrap().doh(), ["dns.google"]);
    }

    #[test]
    fn bad_entries() {
        assert!(
            Allow::parse(["preset:nope"])
                .unwrap_err()
                .contains("there are npm")
        );
        for bad in ["", "a..b", "http://x.com", "*", "x.com/path", "*.*.x"] {
            assert!(Allow::parse([bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn presets_are_well_formed() {
        for (name, hosts) in PRESETS {
            assert!(!hosts.is_empty(), "{name}");
            for h in *hosts {
                assert!(valid_name(h), "{name}: {h}");
            }
        }
    }
}
