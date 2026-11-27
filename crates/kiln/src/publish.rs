//! `kiln component publish`: push a component to an OCI registry and sign
//! it (docs/design/components.md, section 8).
//!
//! - The manifest must compile, as a step using it would.
//! - A `runs: container` component's `image:` is pinned to the digest its
//!   tag has now, in the published `component.yaml`, so the lock pins the
//!   image too.
//! - A version is published once: a tag that already exists is refused, since
//!   a moved tag is what `kiln components update` reports as a probable
//!   compromise.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context as _;
use kiln_oci::{Artifact, Auths, Registry, SigningKey};
use yaml_rust2::{Yaml, YamlLoader};

use crate::Result;

pub(crate) fn run(dir: &Path, to: &str, key: Option<&Path>) -> Result<ExitCode> {
    let (repository, version) = destination(to)?;
    let (dir, root, rel) = crate::component::locate(dir)?;
    let path = dir.join("component.yaml");
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let docs = YamlLoader::load_from_str(&text).with_context(|| path.display().to_string())?;
    let m = docs
        .first()
        .ok_or_else(|| anyhow::anyhow!("{}: empty", path.display()))?;
    if !compiles(m, &root, &rel)? {
        return Ok(ExitCode::FAILURE);
    }
    let key = key
        .map(|k| -> Result<SigningKey> {
            let pem = std::fs::read_to_string(k).with_context(|| k.display().to_string())?;
            SigningKey::from_pem(&pem).with_context(|| k.display().to_string())
        })
        .transpose()?;

    let registry = Registry::new(auths(&repository)?);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        if registry.digest(&repository, &version).await?.is_some() {
            anyhow::bail!(
                "{repository}:{version} already exists: a version is published once; publish a new one"
            );
        }
        let config = match (m["runs"].as_str(), m["image"].as_str()) {
            (Some("container"), Some(image)) if !image.contains('@') => {
                let pinned = registry
                    .pin_image(image)
                    .await
                    .with_context(|| format!("pinning the component's image {image}"))?;
                eprintln!("image: {pinned}");
                pin(&text, image, &pinned)
            }
            _ => text.clone(),
        };
        let artifact = Artifact::pack(&dir, config.into_bytes())?;
        let digest = registry
            .push(&repository, &version, &artifact)
            .await
            .with_context(|| format!("pushing {repository}:{version}"))?;
        if let Some(key) = &key {
            let bundle = key.sign(&repository, &digest)?;
            let size = artifact.manifest().0.len() as u64;
            registry
                .attach(&repository, &digest, size, &bundle)
                .await
                .with_context(|| format!("attaching the signature to {repository}@{digest}"))?;
            eprintln!("signed {repository}@{digest}");
        } else {
            eprintln!("not signed: sign it with cosign sign {repository}@{digest}");
        }
        println!("{repository}@{digest}");
        Ok(ExitCode::SUCCESS)
    })
}

/// `repository:version`, the version exact semver.
fn destination(to: &str) -> Result<(String, String)> {
    let (repository, version) = to
        .rsplit_once(':')
        .filter(|(r, v)| !v.contains('/') && !r.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "--to {to:?}: give a repository and a version, such as ghcr.io/acme/deploy:1.2.0"
            )
        })?;
    // Checks the host and the name, as a `uses:` would.
    kiln_oci::Ref::parse(
        &format!("{repository}@{version}"),
        &kiln_oci::Prefixes::with_kiln("invalid.invalid/"),
    )
    .with_context(|| format!("--to {to:?}"))?;
    if !repository
        .split('/')
        .next()
        .is_some_and(|h| h.contains('.') || h.contains(':') || h == "localhost")
    {
        anyhow::bail!("--to {to:?}: name the repository with its registry host");
    }
    let v = kiln_oci::version::tag_version(version).ok_or_else(|| {
        anyhow::anyhow!("--to {to:?}: the version is an exact semver version, such as 1.2.0")
    })?;
    // Tags are written without the `v`, the OCI convention.
    Ok((repository.to_owned(), v.to_string()))
}

/// Registry credentials: Docker's config.json, and KILN_REGISTRY_AUTH for
/// the destination's host.
fn auths(repository: &str) -> Result<Auths> {
    let config = std::env::var_os("DOCKER_CONFIG")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".docker")))
        .map(|d| d.join("config.json"));
    let mut auths = match config {
        Some(c) => Auths::from_docker_config(&c)?,
        None => Auths::anonymous(),
    };
    if let Ok(pair) = std::env::var("KILN_REGISTRY_AUTH") {
        let (user, pass) = pair
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("KILN_REGISTRY_AUTH is user:token"))?;
        auths.insert(kiln_oci::reference::split(repository).0, user, pass);
    }
    Ok(auths)
}

/// The manifest with its top-level `image:` value replaced.
fn pin(text: &str, image: &str, pinned: &str) -> String {
    let mut out = String::with_capacity(text.len() + 80);
    let mut done = false;
    for line in text.split_inclusive('\n') {
        if !done && line.starts_with("image:") && line.contains(image) {
            out.push_str(&line.replacen(image, pinned, 1));
            done = true;
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Compiles a pipeline with one step using the component, its required
/// inputs filled in and its needs granted, and prints the diagnostics.
fn compiles(m: &Yaml, root: &Path, rel: &str) -> Result<bool> {
    let mut with = serde_json::Map::new();
    if let Some(inputs) = m["inputs"].as_hash() {
        for (name, spec) in inputs {
            let (ty, has_default) = match spec {
                Yaml::Hash(_) => (
                    spec["type"].as_str().unwrap_or("string"),
                    !spec["default"].is_badvalue(),
                ),
                _ => (spec.as_str().unwrap_or("string"), false),
            };
            if has_default {
                continue;
            }
            let value = match ty {
                "bool" => serde_json::Value::Bool(false),
                "int" => serde_json::Value::from(0),
                "list(string)" => serde_json::Value::Array(Vec::new()),
                _ => serde_json::Value::String("x".into()),
            };
            with.insert(name.as_str().unwrap_or_default().to_owned(), value);
        }
    }
    let list = |y: &Yaml| -> Vec<String> {
        y.as_vec()
            .map(|v| {
                v.iter()
                    .filter_map(|i| i.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let secrets = list(&m["needs"]["secrets"]);
    let identities = list(&m["needs"]["identity"]);
    let mut src = format!(
        "version: 0\non: [push]\njobs:\n  publish:\n    image: debian:12-slim\n    steps:\n      - uses: ./{rel}\n        with: {}\n",
        serde_json::Value::Object(with)
    );
    if !secrets.is_empty() {
        src.push_str(&format!(
            "        secrets: {}\n",
            serde_json::to_string(&secrets)?
        ));
    }
    if !identities.is_empty() {
        let grants: Vec<_> = identities
            .iter()
            .map(|n| serde_json::json!({"name": n, "audience": "kiln-publish-check"}))
            .collect();
        src.push_str(&format!(
            "        identity: {}\n",
            serde_json::Value::Array(grants)
        ));
    }
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)?;
    let files = kiln_pipeline::FsFiles::new(root);
    match kiln_pipeline::compile_with_files(
        &format!("{rel}/component.yaml"),
        &src,
        &files,
        &mut checker,
    ) {
        Ok(_) => Ok(true),
        Err(d) => {
            eprintln!("{d}");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations() {
        assert_eq!(
            destination("ghcr.io/acme/x:v1.2.0").unwrap(),
            ("ghcr.io/acme/x".into(), "1.2.0".into())
        );
        assert_eq!(
            destination("localhost:5000/x:0.1.0").unwrap(),
            ("localhost:5000/x".into(), "0.1.0".into())
        );
        for bad in [
            "ghcr.io/acme/x",
            "ghcr.io/acme/x:1.2",
            "acme/x:1.0.0",
            "localhost:5000/x",
            "ghcr.io/acme/x:latest",
        ] {
            assert!(destination(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pins_the_top_level_image() {
        let text = "name: x\nruns: container\nimage: alpine:3.22   # comment\npost:\n  image: alpine:3.22\n";
        assert_eq!(
            pin(text, "alpine:3.22", "alpine:3.22@sha256:ab"),
            "name: x\nruns: container\nimage: alpine:3.22@sha256:ab   # comment\npost:\n  image: alpine:3.22\n"
        );
    }
}
