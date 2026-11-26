//! Stored secrets (docs/design/secrets.md, section 4; ADR-0018): key
//! checks at startup, rotation, and rows moved between secrets. Skipped when
//! no Postgres is available.

use std::path::{Path, PathBuf};

use kiln_server::secrets::{Keyring, SecretContext, keyfile, rotate};
use kiln_server::{App, Config};
use kiln_store::secrets::{PutOutcome, PutSecret};
use kiln_store::{OrgId, Store};
use secrecy::ExposeSecret;
use uuid::Uuid;

struct Keys {
    dir: PathBuf,
}

impl Keys {
    fn new() -> Keys {
        let dir = std::env::temp_dir().join(format!("kiln-secrets-it-{}", Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("blobs")).unwrap();
        Keys { dir }
    }

    fn key(&self, name: &str) -> PathBuf {
        let p = self.dir.join(name);
        if !p.exists() {
            keyfile::generate(&p).unwrap();
        }
        p
    }

    /// A config with these key files: the first is the primary.
    fn config(&self, keys: &[&Path]) -> Config {
        let storage = format!("file://{}", self.dir.join("blobs").display());
        let primary = keys.first().map(|p| p.display().to_string());
        let old = keys[keys.len().min(1)..]
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(",");
        Config::load(None, |k| match k {
            "DATABASE_URL" => Some("unused: the test passes its own store".into()),
            "KILN_ADMIN_TOKEN" => Some(kiln_server::testing::TEST_TOKEN.into()),
            "KILN_STORAGE" => Some(storage.clone()),
            "KILN_ORG" => Some("acme".into()),
            "KILN_SECRETS_KEY_FILE" => primary.clone(),
            "KILN_SECRETS_OLD_KEY_FILES" => Some(old.clone()),
            _ => None,
        })
        .unwrap()
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const VALUES: [(&str, &str); 3] = [
    ("NPM_TOKEN", "npm_0123456789abcdefghij"),
    (
        "DEPLOY_KEY",
        "-----BEGIN KEY-----\nabcdefgh\n-----END KEY-----\n",
    ),
    ("SLACK_TOKEN", "xoxb-1111-2222-abcdefgh"),
];

async fn store_values(store: &Store, keys: &Keyring, org: OrgId, project: Uuid) {
    for (i, (name, value)) in VALUES.into_iter().enumerate() {
        let project_id = (i != 2).then_some(project);
        let ctx = SecretContext {
            org,
            project: project_id,
            name,
            version: 1,
        };
        let sealed = keys.seal(ctx, value.as_bytes()).await.unwrap();
        let put = PutSecret {
            project_id,
            name: name.into(),
            expected: None,
            sealed,
            rule: None,
            by: "admin".into(),
        };
        assert_eq!(
            store.put_secret(org, put).await.unwrap(),
            PutOutcome::Created
        );
    }
}

async fn assert_values_open(store: &Store, keys: &Keyring, org: OrgId, project: Uuid) {
    for (i, (name, value)) in VALUES.into_iter().enumerate() {
        let project_id = (i != 2).then_some(project);
        let row = store
            .sealed_secret(org, project_id, name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.sealed.kek_id, keys.primary_id());
        let ctx = SecretContext {
            org,
            project: project_id,
            name,
            version: 1,
        };
        let plain = keys.open(ctx, &row.sealed).await.unwrap();
        assert_eq!(plain.expose_secret(), value.as_bytes());
    }
}

async fn start(store: &Store, config: &Config) -> Result<App, String> {
    App::new(store.clone(), config)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn rotation_rewraps_every_data_key_and_startup_checks_the_keys() {
    let Some(store) = kiln_store::testing::database().await else {
        return;
    };
    let k = Keys::new();
    let (a, b, c) = (k.key("a.key"), k.key("b.key"), k.key("c.key"));
    // No key and no secrets: the server starts without stored secrets.
    let app = start(&store, &k.config(&[])).await.unwrap();
    assert!(app.secrets.is_none());
    let app = start(&store, &k.config(&[&a])).await.unwrap();
    let ring_a = app.secrets.clone().unwrap();
    let org = app.org;
    let project = store
        .ensure_project(org, "https://git.test/acme/app", "app", "main")
        .await
        .unwrap()
        .id;
    store_values(&store, &ring_a, org, project).await;

    // Secrets exist: no key, or a key that didn't seal them, won't start.
    let err = start(&store, &k.config(&[])).await.err().unwrap();
    assert!(err.contains("3 secrets are stored"), "{err}");
    let err = start(&store, &k.config(&[&c])).await.err().unwrap();
    assert!(err.contains(ring_a.primary_id()), "{err}");
    assert!(err.contains("add that key file back"), "{err}");

    // B is the new key and A the old one: it starts, and rotation is due.
    let config = k.config(&[&b, &a]);
    let app = start(&store, &config).await.unwrap();
    let ring_ba = app.secrets.clone().unwrap();
    let warnings = rotate::check_keys(&store, Some(&ring_ba)).await.unwrap();
    assert_eq!(
        warnings,
        [format!(
            "3 secrets are still wrapped by old key {}: run kiln-server rotate-key",
            ring_a.primary_id()
        )]
    );
    let report = rotate::rotate(&store, &ring_ba).await.unwrap();
    assert_eq!(
        report,
        rotate::Report {
            rewrapped: 3,
            ..Default::default()
        }
    );
    // Again: nothing left to do.
    assert_eq!(
        rotate::rotate(&store, &ring_ba).await.unwrap(),
        rotate::Report::default()
    );
    let warnings = rotate::check_keys(&store, Some(&ring_ba)).await.unwrap();
    assert_eq!(
        warnings,
        [format!(
            "old key {} wraps no secrets any more: remove it from secrets.old_key_files",
            ring_a.primary_id()
        )]
    );
    // A can go: B alone opens everything.
    let app = start(&store, &k.config(&[&b])).await.unwrap();
    assert_values_open(&store, app.secrets.as_ref().unwrap(), org, project).await;
}

#[tokio::test]
async fn a_value_moved_to_another_secret_does_not_open() {
    let Some(store) = kiln_store::testing::database().await else {
        return;
    };
    let k = Keys::new();
    let (a, b) = (k.key("a.key"), k.key("b.key"));
    let app = start(&store, &k.config(&[&a])).await.unwrap();
    let keys = app.secrets.clone().unwrap();
    let org = app.org;
    let app_project = store
        .ensure_project(org, "https://git.test/acme/app", "app", "main")
        .await
        .unwrap()
        .id;
    let web = store
        .ensure_project(org, "https://git.test/acme/web", "web", "main")
        .await
        .unwrap()
        .id;
    store_values(&store, &keys, org, app_project).await;
    // Someone who can write to the database copies app's NPM_TOKEN into a
    // secret of web's.
    let ctx = SecretContext {
        org,
        project: Some(web),
        name: "NPM_TOKEN",
        version: 1,
    };
    let decoy = keys.seal(ctx, b"web-token-0123456789").await.unwrap();
    store
        .put_secret(
            org,
            PutSecret {
                project_id: Some(web),
                name: "NPM_TOKEN".into(),
                expected: None,
                sealed: decoy,
                rule: None,
                by: "admin".into(),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE secrets AS dst
         SET wrapped_key = src.wrapped_key, ciphertext = src.ciphertext, kek_id = src.kek_id
         FROM secrets AS src
         WHERE src.org_id = $1 AND src.project_id = $2 AND src.name = 'NPM_TOKEN'
           AND dst.org_id = $1 AND dst.project_id = $3 AND dst.name = 'NPM_TOKEN'",
    )
    .bind(org.as_uuid())
    .bind(app_project)
    .bind(web)
    .execute(store.pool())
    .await
    .unwrap();
    let row = store
        .sealed_secret(org, Some(web), "NPM_TOKEN")
        .await
        .unwrap()
        .unwrap();
    assert!(keys.open(ctx, &row.sealed).await.is_err());
    // Rotation reports it rather than rewrapping it, and goes on with the
    // rest.
    let ring_ba = start(&store, &k.config(&[&b, &a]))
        .await
        .unwrap()
        .secrets
        .unwrap();
    let report = rotate::rotate(&store, &ring_ba).await.unwrap();
    assert_eq!(report.rewrapped, 3);
    assert_eq!(report.left, 1);
    assert_eq!(report.failed.len(), 1);
    assert!(
        report.failed[0].contains("secret NPM_TOKEN")
            && report.failed[0].contains(&web.to_string()),
        "{:?}",
        report.failed
    );
}
