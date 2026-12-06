//! Stored secrets (design/secrets.md, section 4; ADR-0018): key
//! checks at startup, rotation, and rows moved between secrets. Skipped when
//! no Postgres is available.

use std::path::{Path, PathBuf};

use hod_server::secrets::{Keyring, SecretContext, keyfile, rotate};
use hod_server::{App, Config};
use hod_store::secrets::{PutOutcome, PutSecret};
use hod_store::{OrgId, Store};
use secrecy::ExposeSecret;
use uuid::Uuid;

struct Keys {
    dir: PathBuf,
}

impl Keys {
    fn new() -> Keys {
        let dir = std::env::temp_dir().join(format!("hod-secrets-it-{}", Uuid::now_v7()));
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
            "HOD_ADMIN_TOKEN" => Some(hod_server::testing::TEST_TOKEN.into()),
            "HOD_STORAGE" => Some(storage.clone()),
            "HOD_ORG" => Some("acme".into()),
            "HOD_SECRETS_KEY_FILE" => primary.clone(),
            "HOD_SECRETS_OLD_KEY_FILES" => Some(old.clone()),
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
    ("NPM_TOKEN", "npm_0123456789abcdefghij"), // gitleaks:allow
    (
        "DEPLOY_KEY",
        "-----BEGIN KEY-----\nabcdefgh\n-----END KEY-----\n",
    ),
    ("SLACK_TOKEN", "xoxb-1111-2222-abcdefgh"),
];

/// Seals `value` as version 1 of `name`, for `project` or org-wide, and
/// stores it as `admin` with `rule`: what the store says it did.
pub(crate) async fn put_new(
    store: &Store,
    keys: &Keyring,
    org: OrgId,
    project: Option<Uuid>,
    name: &str,
    value: &[u8],
    rule: Option<&str>,
) -> PutOutcome {
    let ctx = SecretContext {
        org,
        project,
        name,
        version: 1,
    };
    let sealed = keys.seal(ctx, value).await.unwrap();
    let put = PutSecret {
        project_id: project,
        name: name.into(),
        expected: None,
        sealed,
        rule: rule.map(Into::into),
        components: None,
        pins: None,
        by: "admin".into(),
    };
    store.put_secret(org, put).await.unwrap()
}

async fn store_values(store: &Store, keys: &Keyring, org: OrgId, project: Uuid) {
    for (i, (name, value)) in VALUES.into_iter().enumerate() {
        let project = (i != 2).then_some(project);
        let out = put_new(store, keys, org, project, name, value.as_bytes(), None).await;
        assert_eq!(out, PutOutcome::Created);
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
    let Some(store) = hod_store::testing::database().await else {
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
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0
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
        [
            format!(
                "3 secrets are still wrapped by old key {}: run hod-server rotate-key",
                ring_a.primary_id()
            ),
            format!(
                "1 OIDC signing key still wrapped by old key {}: run hod-server rotate-key",
                ring_a.primary_id()
            )
        ]
    );
    let report = rotate::rotate(&store, &ring_ba).await.unwrap();
    assert_eq!(
        report,
        rotate::Report {
            rewrapped: 4,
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
async fn signing_keys_never_stop_the_server_starting() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let k = Keys::new();
    let (a, c) = (k.key("a.key"), k.key("c.key"));
    // A key, no secrets: the server makes a signing key with it.
    let app = start(&store, &k.config(&[&a])).await.unwrap();
    let first = store.oidc_keys().await.unwrap();
    assert_eq!(first.len(), 1);
    drop(app);
    // The key is gone: the server still starts, with no issuer.
    let app = start(&store, &k.config(&[])).await.unwrap();
    assert!(app.oidc.is_none());
    // Another key: it starts, warns, and a new signing key replaces the one
    // it can't open.
    let app = start(&store, &k.config(&[&c])).await.unwrap();
    let ring_c = app.secrets.clone().unwrap();
    let keys = store.oidc_keys().await.unwrap();
    assert_eq!(keys.len(), 1, "the unopenable key retired: {keys:?}");
    assert_eq!(keys[0].sealed.kek_id, ring_c.primary_id());
    assert_ne!(keys[0].kid, first[0].kid);
    app.oidc
        .as_ref()
        .unwrap()
        .sign(&Default::default())
        .await
        .unwrap();
    assert!(
        rotate::check_keys(&store, Some(&ring_c))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_value_moved_to_another_secret_does_not_open() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let k = Keys::new();
    let (a, b) = (k.key("a.key"), k.key("b.key"));
    let app = start(&store, &k.config(&[&a])).await.unwrap();
    let keys = app.secrets.clone().unwrap();
    let org = app.org;
    let app_project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0
        .id;
    let web = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/web"),
            "web",
            "main",
        )
        .await
        .unwrap()
        .0
        .id;
    store_values(&store, &keys, org, app_project).await;
    // Someone who can write to the database copies app's NPM_TOKEN into a
    // secret of web's.
    let decoy = b"web-token-0123456789";
    put_new(&store, &keys, org, Some(web), "NPM_TOKEN", decoy, None).await;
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
    let ctx = SecretContext {
        org,
        project: Some(web),
        name: "NPM_TOKEN",
        version: 1,
    };
    assert!(keys.open(ctx, &row.sealed).await.is_err());
    // Rotation reports it rather than rewrapping it, and goes on with the
    // rest.
    let ring_ba = start(&store, &k.config(&[&b, &a]))
        .await
        .unwrap()
        .secrets
        .unwrap();
    let report = rotate::rotate(&store, &ring_ba).await.unwrap();
    assert_eq!(report.rewrapped, 4, "3 secrets and the OIDC signing key");
    assert_eq!(report.left, 1);
    assert_eq!(report.failed.len(), 1);
    assert!(
        report.failed[0].contains("secret NPM_TOKEN")
            && report.failed[0].contains(&web.to_string()),
        "{:?}",
        report.failed
    );
}

/// Calls the API; returns the status and the body as text.
async fn call(
    s: &hod_server::testing::TestServer,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, String) {
    let mut r = hod_tls::client()
        .request(method, format!("{}/api/v1{path}", s.url))
        .bearer_auth(hod_server::testing::TEST_TOKEN);
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

/// The value and the forms of it a careless response might hold.
fn forms(value: &str) -> Vec<String> {
    use base64::Engine;
    vec![
        value.to_string(),
        base64::engine::general_purpose::STANDARD.encode(value),
        hex::encode(value),
        value.chars().rev().collect(),
    ]
}

#[tokio::test]
async fn secrets_are_set_listed_changed_and_deleted_without_values() {
    use reqwest::Method;
    let Some(s) = hod_server::testing::TestServer::start().await else {
        return;
    };
    s.app
        .store
        .ensure_project(
            s.app.org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap();
    let value = "npm_s3cr3t-value-0123456789";
    let bodies = std::cell::RefCell::new(Vec::new());
    let expect = async |method: Method, path: &str, body, status: u16| {
        let (got, text) = call(&s, method.clone(), path, body).await;
        assert_eq!(got, status, "{method} {path}: {text}");
        bodies.borrow_mut().push(text.clone());
        text
    };
    let project = "/orgs/acme/projects/app/secrets/NPM_TOKEN";
    let org = "/orgs/acme/secrets/NPM_TOKEN";
    let set = |rule: Option<&str>| {
        let mut b = serde_json::json!({ "value": value });
        if let Some(r) = rule {
            b["rule"] = r.into();
        }
        Some(b)
    };
    let created = expect(Method::PUT, project, set(None), 201).await;
    let created: hod_api::Secret = serde_json::from_str(&created).unwrap();
    assert_eq!(created.project.as_deref(), Some("app"));
    assert_eq!((created.version, created.rule.as_str()), (1, ""));
    let replaced = expect(
        Method::PUT,
        project,
        set(Some(" event.is_default_branch ")),
        200,
    )
    .await;
    let replaced: hod_api::Secret = serde_json::from_str(&replaced).unwrap();
    assert_eq!(
        (replaced.version, replaced.rule.as_str()),
        (2, "event.is_default_branch")
    );
    // A new value without a rule keeps the rule.
    let kept = expect(Method::PUT, project, set(None), 200).await;
    let kept: hod_api::Secret = serde_json::from_str(&kept).unwrap();
    assert_eq!(
        (kept.version, kept.rule.as_str()),
        (3, "event.is_default_branch")
    );
    expect(Method::PUT, org, set(None), 201).await;
    expect(
        Method::PUT,
        "/orgs/acme/secrets/SLACK_TOKEN",
        set(Some("event.type == \"tag\"")),
        201,
    )
    .await;

    let list = |text: String| -> Vec<String> {
        let l: hod_api::SecretList = serde_json::from_str(&text).unwrap();
        l.secrets
            .into_iter()
            .map(|s| format!("{}/{}", s.project.unwrap_or_default(), s.name))
            .collect()
    };
    assert_eq!(
        list(expect(Method::GET, "/orgs/acme/secrets", None, 200).await),
        ["/NPM_TOKEN", "/SLACK_TOKEN", "app/NPM_TOKEN"]
    );
    assert_eq!(
        list(expect(Method::GET, "/orgs/acme/secrets?project=app", None, 200).await).len(),
        3
    );
    expect(Method::GET, project, None, 200).await;
    expect(Method::GET, org, None, 200).await;

    // The rule changes alone; the value and version stay.
    let patched = expect(
        Method::PATCH,
        project,
        Some(serde_json::json!({ "rule": "" })),
        200,
    )
    .await;
    let patched: hod_api::Secret = serde_json::from_str(&patched).unwrap();
    assert_eq!((patched.version, patched.rule.as_str()), (3, ""));
    let row = s
        .app
        .store
        .sealed_secret(s.app.org, Some(created_id(&s).await), "NPM_TOKEN")
        .await
        .unwrap()
        .unwrap();
    let ctx = SecretContext {
        org: s.app.org,
        project: row.project_id,
        name: "NPM_TOKEN",
        version: 3,
    };
    let plain = s.app.secrets.as_ref().unwrap().open(ctx, &row.sealed).await;
    assert_eq!(plain.unwrap().expose_secret(), value.as_bytes());

    // Refusals, none quoting the value.
    for (body, path, want, status) in [
        (
            set(None),
            "/orgs/acme/secrets/bad-name",
            "not a secret name",
            400,
        ),
        (
            Some(serde_json::json!({ "value": "short" })),
            org,
            "values under 8 can't be masked",
            400,
        ),
        (
            Some(serde_json::json!({ "value": "{\n}\n[\n]\n{\n}\n" })),
            org,
            "none of its lines",
            400,
        ),
        (
            Some(serde_json::json!({ "value": "x".repeat(48 * 1024 + 1) })),
            org,
            "the limit is 49152",
            400,
        ),
        (set(Some("event.nope")), org, "undefined field 'nope'", 400),
        (set(Some("event.branch")), org, "not a bool", 400),
        (set(Some("event.is_default_branch &&")), org, "rule", 400),
        (
            set(None),
            "/orgs/acme/projects/nope/secrets/X_Y",
            "no project",
            404,
        ),
        (
            Some(serde_json::json!({ "value": value, "extra": 1 })),
            org,
            "unknown field",
            400,
        ),
    ] {
        let text = expect(Method::PUT, path, body, status).await;
        assert!(text.contains(want), "{path}: {text}");
    }
    let text = expect(
        Method::PATCH,
        "/orgs/acme/secrets/MISSING",
        Some(serde_json::json!({ "rule": "true" })),
        404,
    )
    .await;
    assert!(text.contains("no secret MISSING"), "{text}");

    expect(Method::DELETE, org, None, 204).await;
    expect(Method::DELETE, org, None, 404).await;
    expect(Method::GET, org, None, 404).await;
    assert_eq!(
        list(expect(Method::GET, "/orgs/acme/secrets", None, 200).await),
        ["/SLACK_TOKEN", "app/NPM_TOKEN"]
    );

    for text in bodies.borrow().iter() {
        for f in forms(value) {
            assert!(!text.contains(&f), "a response holds the value: {text}");
        }
    }
    assert_no_plaintext(&s.app.store, &[value]).await;
}

async fn created_id(s: &hod_server::testing::TestServer) -> Uuid {
    s.app
        .store
        .list_projects(s.app.org, &hod_store::Visible::All, None)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "app")
        .unwrap()
        .id
}

/// A `pg_dump` of the store's database holds none of `values`, in any of
/// their forms. Needs the test Postgres container; skipped without it,
/// unless HOD_REQUIRE_DOCKER is set.
async fn assert_no_plaintext(store: &Store, values: &[&str]) {
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let out = std::process::Command::new("docker")
        .args([
            "exec",
            "hod-test-postgres",
            "pg_dump",
            "-U",
            "postgres",
            &db,
        ])
        .output();
    let dump = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        other => {
            assert!(
                std::env::var_os("HOD_REQUIRE_DOCKER").is_none(),
                "pg_dump in hod-test-postgres failed: {other:?}"
            );
            eprintln!("skipping the pg_dump check: {other:?}");
            return;
        }
    };
    assert!(
        dump.contains("COPY public.secrets"),
        "no secrets table in the dump"
    );
    for v in values {
        for f in forms(v) {
            assert!(!dump.contains(&f), "the dump holds a secret ({f:?})");
        }
    }
}

#[tokio::test]
async fn without_a_key_the_server_stores_no_secrets() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let k = Keys::new();
    let app = start(&store, &k.config(&[])).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(hod_server::serve(
        std::sync::Arc::new(app),
        listener,
        std::future::pending(),
    ));
    let r = hod_tls::client()
        .put(format!("{url}/api/v1/orgs/acme/secrets/NPM_TOKEN"))
        .bearer_auth(hod_server::testing::TEST_TOKEN)
        .json(&serde_json::json!({ "value": "npm_0123456789" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    assert!(r.text().await.unwrap().contains("hod-server generate-key"));
    task.abort();
}

/// Input pins come with the seal, are checked, show in the secret, stay
/// when a new value names none or the same components, and go with the
/// seal.
#[tokio::test]
async fn pins_come_and_go_with_the_seal() {
    use reqwest::Method;
    let Some(s) = hod_server::testing::TestServer::start().await else {
        return;
    };
    let path = "/orgs/acme/secrets/NPM_TOKEN";
    let value = "npm_s3cr3t-value-0123456789";
    let put = async |body: serde_json::Value, status: u16| -> String {
        let mut b = serde_json::json!({ "value": value });
        for (k, v) in body.as_object().unwrap() {
            b[k] = v.clone();
        }
        let (got, text) = call(&s, Method::PUT, path, Some(b)).await;
        assert_eq!(got, status, "{text}");
        text
    };
    let secret = |text: String| -> hod_api::Secret { serde_json::from_str(&text).unwrap() };
    // Pins without components pin nothing.
    let e = put(
        serde_json::json!({"pins": {"registry": ["https://a/"]}}),
        400,
    )
    .await;
    assert!(e.contains("give components too"), "{e}");
    // Nor with an empty list of them: refused, not dropped.
    let e = put(
        serde_json::json!({"components": [], "pins": {"registry": ["https://a/"]}}),
        400,
    )
    .await;
    assert!(e.contains("an empty components list takes none"), "{e}");
    for (pins, why) in [
        (serde_json::json!({"1x": ["a"]}), "isn't an input name"),
        (serde_json::json!({"registry": []}), "one to 32 values"),
        (
            serde_json::json!({"registry": [" https://a/"]}),
            "compared exactly",
        ),
    ] {
        let e = put(
            serde_json::json!({"components": ["hod/npm-publish"], "pins": pins}),
            400,
        )
        .await;
        assert!(e.contains(why), "{e}");
    }
    let s1 = secret(
        put(
            serde_json::json!({
                "components": ["hod/npm-publish"],
                "pins": {"registry": ["https://npm.acme.internal/"], "scope": [""]},
            }),
            201,
        )
        .await,
    );
    assert_eq!(s1.components, ["hod/npm-publish"]);
    assert_eq!(s1.pins["registry"], ["https://npm.acme.internal/"]);
    assert_eq!(s1.pins["scope"], [""]);
    // A new value alone keeps the seal and its pins.
    let s2 = secret(put(serde_json::json!({}), 200).await);
    assert_eq!((&s2.components, &s2.pins), (&s1.components, &s1.pins));
    // The same components again (rotating with --component): they stay.
    let s5 = secret(put(serde_json::json!({"components": ["hod/npm-publish"]}), 200).await);
    assert_eq!((s5.components, s5.pins), (s1.components, s1.pins));
    // New components without pins: the old pins don't carry over.
    let s4 = secret(put(serde_json::json!({"components": ["hod/deploy"]}), 200).await);
    assert_eq!(s4.components, ["hod/deploy"]);
    assert!(s4.pins.is_empty(), "{s4:?}");
    // No components: no seal, no pins.
    let s3 = secret(put(serde_json::json!({"components": []}), 200).await);
    assert!(s3.components.is_empty() && s3.pins.is_empty(), "{s3:?}");
}
