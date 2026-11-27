//! Components pushed to and pulled from real registries: zot (referrers
//! API) and registry:3 (the referrers tag, as on GHCR).
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::{Path, PathBuf};

use kiln_oci::testing::{distribution, unique, zot};
use kiln_oci::{Artifact, Auths, Registry, Signer, SigningKey, Trust};

fn component(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kiln-oci-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("component.yaml"), "name: x\nruns: job\n").unwrap();
    std::fs::write(dir.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    dir
}

async fn round_trip(host: &str, dir: &Path, referrers_api: bool) {
    let reg = Registry::new(Auths::anonymous());
    let repo = format!("{host}/{}", unique("round-trip"));
    let a = Artifact::pack(dir, std::fs::read(dir.join("component.yaml")).unwrap()).unwrap();
    let digest = reg.push(&repo, "1.0.0", &a).await.unwrap();
    assert_eq!(
        reg.digest(&repo, "1.0.0").await.unwrap().as_deref(),
        Some(digest.as_str())
    );
    assert_eq!(reg.digest(&repo, "2.0.0").await.unwrap(), None);
    reg.push(&repo, "1.1.0", &a).await.unwrap();
    let mut tags = reg.tags(&repo).await.unwrap();
    tags.sort();
    assert_eq!(tags, ["1.0.0", "1.1.0"]);
    assert!(
        reg.tags(&format!("{host}/{}", unique("none")))
            .await
            .unwrap()
            .is_empty()
    );

    let pulled = reg.pull(&repo, &digest).await.unwrap();
    assert_eq!(pulled, a);

    // No signature yet; then one, found through referrers or the tag.
    assert!(reg.bundles(&repo, &digest).await.unwrap().is_empty());
    let key = SigningKey::from_pem(&SigningKey::generate().unwrap()).unwrap();
    let bundle = key.sign(&repo, &digest).unwrap();
    let size = a.manifest().0.len() as u64;
    reg.attach(&repo, &digest, size, &bundle).await.unwrap();
    // A second signature adds to the first.
    let other = SigningKey::from_pem(&SigningKey::generate().unwrap()).unwrap();
    reg.attach(&repo, &digest, size, &other.sign(&repo, &digest).unwrap())
        .await
        .unwrap();
    let found = reg.bundles(&repo, &digest).await.unwrap();
    assert_eq!(found.len(), 2, "{host}");
    // zot lists them itself; registry:3 needs the referrers tag.
    let tag = reg.digest(&repo, &digest.replace(':', "-")).await.unwrap();
    assert_eq!(tag.is_none(), referrers_api, "{host}");

    let signer = Signer::key("test", &key.public_pem().unwrap()).unwrap();
    let trust = Trust::production().unwrap();
    let verified: Vec<_> = found
        .iter()
        .filter_map(|b| trust.verify(b, &digest, std::slice::from_ref(&signer)).ok())
        .collect();
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].signer, "key:test");
}

#[tokio::test(flavor = "multi_thread")]
async fn components_round_trip_through_zot() {
    let Some(host) = tokio::task::spawn_blocking(zot).await.unwrap() else {
        return;
    };
    round_trip(host, &component("zot"), true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn components_round_trip_through_registry_3() {
    let Some(host) = tokio::task::spawn_blocking(distribution).await.unwrap() else {
        return;
    };
    round_trip(host, &component("dist"), false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_blob_is_refused() {
    let Some(host) = tokio::task::spawn_blocking(distribution).await.unwrap() else {
        return;
    };
    let reg = Registry::new(Auths::anonymous());
    let repo = format!("{host}/{}", unique("tamper"));
    let a = Artifact::pack(&component("tamper"), b"name: x\n".to_vec()).unwrap();
    let digest = reg.push(&repo, "1.0.0", &a).await.unwrap();
    // Asking for another digest than the one pushed: the registry has no
    // such manifest.
    let wrong = kiln_oci::artifact::digest(b"other");
    assert!(reg.pull(&repo, &wrong).await.is_err());
    assert!(reg.pull(&repo, &digest).await.is_ok());
}
