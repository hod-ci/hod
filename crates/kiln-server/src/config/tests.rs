use super::*;
use secrecy::ExposeSecret;

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |k| {
        vars.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string())
    }
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn database_settings_have_defaults_and_take_durations() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.database, kiln_store::DbSettings::default());
    let mut vars = base.to_vec();
    vars.extend_from_slice(&[
        ("KILN_DATABASE_MAX_CONNECTIONS", "40"),
        ("KILN_DATABASE_STATEMENT_TIMEOUT", "2m"),
        ("KILN_DATABASE_LOCK_TIMEOUT", "5s"),
    ]);
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(
        c.database,
        kiln_store::DbSettings {
            max_connections: 40,
            statement_timeout: std::time::Duration::from_secs(120),
            lock_timeout: std::time::Duration::from_secs(5),
        }
    );
    let mut vars = base.to_vec();
    vars.push(("KILN_DATABASE_MAX_CONNECTIONS", "2"));
    assert!(
        Config::load(None, env(&vars)).is_err(),
        "too few connections"
    );
}

#[test]
fn cache_limits_have_defaults_and_take_sizes() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.cache_scope_limit, 10 << 30);
    assert_eq!(c.cache_keep_days, 7);
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[
        ("KILN_CACHE_SCOPE_LIMIT", "500M"),
        ("KILN_CACHE_KEEP_DAYS", "3"),
    ])
    .unwrap();
    assert_eq!(c.cache_scope_limit, 500 << 20);
    assert_eq!(c.cache_keep_days, 3);
    assert_eq!(
        with(&[("KILN_CACHE_SCOPE_LIMIT", "4096")])
            .unwrap()
            .cache_scope_limit,
        4096
    );
    for bad in ["G", "-1G", "0", "1.5G", "99999999999T"] {
        assert!(with(&[("KILN_CACHE_SCOPE_LIMIT", bad)]).is_err(), "{bad:?}");
    }
    assert!(with(&[("KILN_CACHE_KEEP_DAYS", "0")]).is_err());
}

#[test]
fn job_timeouts_have_defaults_and_take_durations() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.job_timeout, std::time::Duration::from_secs(6 * 3600));
    assert_eq!(c.max_job_timeout, None);
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[("KILN_JOB_TIMEOUT", "1h"), ("KILN_MAX_JOB_TIMEOUT", "2d")]).unwrap();
    assert_eq!(c.job_timeout, std::time::Duration::from_secs(3600));
    assert_eq!(
        c.max_job_timeout,
        Some(std::time::Duration::from_secs(2 * 86400))
    );
    assert!(with(&[("KILN_JOB_TIMEOUT", "60")]).is_err());
    assert!(
        with(&[("KILN_MAX_JOB_TIMEOUT", "1h")]).is_err(),
        "shorter than 6h"
    );
}

#[test]
fn shutdown_timeout_defaults_to_25_seconds() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.shutdown_timeout, std::time::Duration::from_secs(25));
    let mut vars = base.to_vec();
    vars.push(("KILN_SHUTDOWN_TIMEOUT", "1m"));
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(c.shutdown_timeout, std::time::Duration::from_secs(60));
    vars.pop();
    vars.push(("KILN_SHUTDOWN_TIMEOUT", "0s"));
    assert!(Config::load(None, env(&vars)).is_err(), "at least 1s");
}

#[test]
fn secrets_stay_out_of_debug_output() {
    const RUNNER: &str = "a-runner-token-of-32-characters!!";
    let c = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "postgres://kiln:db-password@db/kiln"),
            ("KILN_ADMIN_TOKEN", TOKEN),
            ("KILN_RUNNER_TOKEN", RUNNER),
        ]),
    )
    .unwrap();
    let debug = format!("{c:?}");
    for secret in [TOKEN, RUNNER, "db-password"] {
        assert!(!debug.contains(secret), "{secret} in {debug}");
    }
}

#[test]
fn defaults_and_environment() {
    let c = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "postgres://db"),
            ("KILN_ADMIN_TOKEN", TOKEN),
        ]),
    )
    .unwrap();
    assert_eq!(c.listen.to_string(), "0.0.0.0:8080");
    assert_eq!(c.public_url, "http://localhost:8080");
    assert_eq!(c.storage, "file:///var/lib/kiln/blobs");
    assert_eq!(c.org, "default");
    assert_eq!(c.git_protocols, ["https"]);
}

#[test]
fn environment_wins_over_the_file() {
    let dir = std::env::temp_dir().join(format!("kiln-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("kiln-server.toml");
    std::fs::write(
        &file,
        format!("database_url = \"postgres://file\"\nadmin_token = \"{TOKEN}\"\norg = \"acme\"\npublic_url = \"https://ci.example.com/\"\n"),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&[("DATABASE_URL", "postgres://env")])).unwrap();
    assert_eq!(c.database_url.expose_secret(), "postgres://env");
    assert_eq!(c.org, "acme");
    assert_eq!(c.public_url, "https://ci.example.com");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn missing_or_weak_secrets_are_errors() {
    let e = Config::load(None, env(&[("KILN_ADMIN_TOKEN", TOKEN)])).unwrap_err();
    assert!(
        e.contains("DATABASE_URL") && e.contains("docker compose"),
        "{e}"
    );
    let e = Config::load(None, env(&[("DATABASE_URL", "postgres://db")])).unwrap_err();
    assert!(e.contains("KILN_ADMIN_TOKEN"), "{e}");
    let e = Config::load(
        None,
        env(&[("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", "short")]),
    )
    .unwrap_err();
    assert!(e.contains("32 characters"), "{e}");
    let e = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "x"),
            ("KILN_ADMIN_TOKEN", TOKEN),
            ("KILN_GIT_PROTOCOLS", "https,ext"),
        ]),
    )
    .unwrap_err();
    assert!(e.contains("\"ext\""), "{e}");
    let e = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "x"),
            ("KILN_ADMIN_TOKEN", TOKEN),
            ("KILN_RUNNER_TOKEN", "short"),
        ]),
    )
    .unwrap_err();
    assert!(e.contains("runner token"), "{e}");
}

#[test]
fn github() {
    const SECRET: &str = "a-github-webhook-secret";
    let key = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../kiln-forge/tests/fixtures/github/test-app-key.pem"
    );
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().github.is_none());
    let c = with(&[
        ("KILN_GITHUB_APP_ID", "123"),
        ("KILN_GITHUB_CLIENT_ID", "Iv1.abc"),
        ("KILN_GITHUB_PRIVATE_KEY_FILE", key),
        ("KILN_GITHUB_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap();
    let g = c.github.unwrap();
    assert_eq!(
        (g.app_id.as_str(), g.client_id.as_str(), g.url.as_str()),
        ("123", "Iv1.abc", "https://github.com")
    );
    assert!(
        g.private_key
            .expose_secret()
            .contains("BEGIN RSA PRIVATE KEY")
    );
    assert!(kiln_forge::GitHub::new(&g).is_ok());
    let debug = format!("{g:?}");
    assert!(
        !debug.contains(SECRET) && !debug.contains("PRIVATE"),
        "secrets stay out of logs: {debug}"
    );
    let e = with(&[("KILN_GITHUB_APP_ID", "123")]).unwrap_err();
    assert!(e.contains("all of"), "{e}");
    let e = with(&[
        ("KILN_GITHUB_APP_ID", "123"),
        ("KILN_GITHUB_PRIVATE_KEY_FILE", "/nonexistent/key.pem"),
        ("KILN_GITHUB_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap_err();
    assert!(e.contains("/nonexistent/key.pem"), "{e}");
    let e = with(&[
        ("KILN_GITHUB_APP_ID", "123"),
        ("KILN_GITHUB_PRIVATE_KEY", "pem"),
        ("KILN_GITHUB_WEBHOOK_SECRET", "short"),
    ])
    .unwrap_err();
    assert!(e.contains("at least 20"), "{e}");
}

#[test]
fn forgejo() {
    const SECRET: &str = "a-webhook-secret-of-32-characters!";
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().forgejo.is_none());
    let c = with(&[
        ("KILN_FORGEJO_URL", "https://forge.test/"),
        ("KILN_FORGEJO_TOKEN", "tok"),
        ("KILN_FORGEJO_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap();
    let f = c.forgejo.unwrap();
    assert_eq!(f.url, "https://forge.test");
    assert!(
        !format!("{f:?}").contains(SECRET),
        "secrets stay out of logs"
    );
    let e = with(&[("KILN_FORGEJO_URL", "https://forge.test")]).unwrap_err();
    assert!(e.contains("all of"), "{e}");
    let e = with(&[
        ("KILN_FORGEJO_URL", "http://forge.test"),
        ("KILN_FORGEJO_TOKEN", "tok"),
        ("KILN_FORGEJO_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap_err();
    assert!(e.contains("KILN_GIT_PROTOCOLS"), "{e}");
    let e = with(&[
        ("KILN_FORGEJO_URL", "https://forge.test"),
        ("KILN_FORGEJO_TOKEN", "tok"),
        ("KILN_FORGEJO_WEBHOOK_SECRET", "short"),
    ])
    .unwrap_err();
    assert!(e.contains("32 characters"), "{e}");
}

#[test]
fn gitlab() {
    const SECRET: &str = "a-webhook-secret-of-32-characters!";
    // whsec_ and 32 bytes, base64.
    const SIGNING: &str = "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().gitlab.is_none());
    let g = with(&[
        ("KILN_GITLAB_URL", "https://gitlab.test/"),
        ("KILN_GITLAB_TOKEN", "glpat-x"),
        ("KILN_GITLAB_SIGNING_TOKEN", SIGNING),
    ])
    .unwrap()
    .gitlab
    .unwrap();
    assert_eq!(g.url, "https://gitlab.test");
    assert!(g.webhook_secret.is_none() && g.signing_token.is_some());
    assert!(
        !format!("{g:?}").contains(SIGNING),
        "secrets stay out of logs"
    );
    // A secret token alone is enough, too.
    let g = with(&[
        ("KILN_GITLAB_URL", "https://gitlab.test"),
        ("KILN_GITLAB_TOKEN", "glpat-x"),
        ("KILN_GITLAB_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap()
    .gitlab
    .unwrap();
    assert!(g.webhook_secret.is_some() && g.signing_token.is_none());

    for (vars, want) in [
        (
            &[
                ("KILN_GITLAB_URL", "https://gitlab.test"),
                ("KILN_GITLAB_TOKEN", "t"),
            ][..],
            "KILN_GITLAB_SIGNING_TOKEN or",
        ),
        (
            &[
                ("KILN_GITLAB_URL", "http://gitlab.test"),
                ("KILN_GITLAB_TOKEN", "t"),
                ("KILN_GITLAB_SIGNING_TOKEN", SIGNING),
            ][..],
            "KILN_GIT_PROTOCOLS",
        ),
        (
            &[
                ("KILN_GITLAB_URL", "https://gitlab.test"),
                ("KILN_GITLAB_TOKEN", "t"),
                ("KILN_GITLAB_WEBHOOK_SECRET", "short"),
            ][..],
            "32 characters",
        ),
        (
            &[
                ("KILN_GITLAB_URL", "https://gitlab.test"),
                ("KILN_GITLAB_TOKEN", "t"),
                ("KILN_GITLAB_SIGNING_TOKEN", "nope"),
            ][..],
            "whsec_",
        ),
    ] {
        let e = with(vars).unwrap_err();
        assert!(e.contains(want), "{vars:?}: {e}");
    }
}

#[test]
fn secrets_key_files_come_from_the_file_or_the_environment() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.secrets_key_file, None);
    assert!(c.secrets_old_key_files.is_empty());
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[
        ("KILN_SECRETS_KEY_FILE", "/run/credentials/kiln/new.key"),
        ("KILN_SECRETS_OLD_KEY_FILES", "/k/a.key, /k/b.key,"),
    ])
    .unwrap();
    assert_eq!(
        c.secrets_key_file.as_deref(),
        Some(Path::new("/run/credentials/kiln/new.key"))
    );
    assert_eq!(
        c.secrets_old_key_files,
        [Path::new("/k/a.key"), Path::new("/k/b.key")]
    );
    // Old keys only open; something has to seal.
    let err = with(&[("KILN_SECRETS_OLD_KEY_FILES", "/k/a.key")]).unwrap_err();
    assert!(err.contains("KILN_SECRETS_KEY_FILE"), "{err}");

    let dir = std::env::temp_dir().join(format!("kiln-config-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("kiln-server.toml");
    std::fs::write(
        &file,
        "[secrets]\nkey_file = \"/k/new.key\"\nold_key_files = [\"/k/old.key\"]\n",
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&base)).unwrap();
    assert_eq!(c.secrets_key_file.as_deref(), Some(Path::new("/k/new.key")));
    assert_eq!(c.secrets_old_key_files, [Path::new("/k/old.key")]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_oidc_issuer_is_the_public_url_unless_set() {
    let base = [
        ("DATABASE_URL", "x"),
        ("KILN_ADMIN_TOKEN", TOKEN),
        ("KILN_PUBLIC_URL", "https://kiln.example.com/"),
    ];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert_eq!(
        with(&[]).unwrap().oidc_issuer_url,
        "https://kiln.example.com"
    );
    let c = with(&[("KILN_OIDC_ISSUER_URL", "https://oidc.example.com/kiln/")]).unwrap();
    assert_eq!(
        c.oidc_issuer_url, "https://oidc.example.com/kiln",
        "no trailing slash"
    );
    for bad in ["ftp://x", "https://x/?a=1", "https://x/#f", "not a url"] {
        let err = with(&[("KILN_OIDC_ISSUER_URL", bad)]).unwrap_err();
        assert!(err.contains("KILN_OIDC_ISSUER_URL"), "{bad}: {err}");
    }

    let dir = std::env::temp_dir().join(format!("kiln-config-oidc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("kiln-server.toml");
    std::fs::write(
        &file,
        "[oidc]\nissuer_url = \"https://bucket.example.com\"\n",
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&base)).unwrap();
    assert_eq!(c.oidc_issuer_url, "https://bucket.example.com");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn components_policy_reads_its_key_files_and_keeps_credentials_apart() {
    let base = [
        ("DATABASE_URL", "x"),
        (
            "KILN_ADMIN_TOKEN",
            "an-admin-token-of-32-characters-or-more",
        ),
    ];
    let dir = std::env::temp_dir().join(format!("kiln-config-components-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pem = kiln_oci::SigningKey::generate().unwrap();
    let public = kiln_oci::SigningKey::from_pem(&pem)
        .unwrap()
        .public_pem()
        .unwrap();
    std::fs::write(dir.join("vendor.pub"), &public).unwrap();
    let file = dir.join("kiln-server.toml");
    std::fs::write(
        &file,
        format!(
            r#"[components]
cooldown_days = 5
prefixes = {{ "acme/" = "registry.acme.com/ci/" }}
own = ["registry.acme.com/ci/**"]
[[components.sources]]
repository = "ghcr.io/vendor/**"
key_file = "{key}"
[[components.sources]]
repository = "ghcr.io/gh/**"
keyless = {{ issuer = "https://token.actions.githubusercontent.com", identity = "https://github.com/gh/*/.github/workflows/release.yml@refs/tags/*" }}
[[components.registries]]
host = "registry.acme.com"
username = "kiln"
password_file = "/run/secrets/registry"
"#,
            key = dir.join("vendor.pub").display()
        ),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&base)).unwrap();
    assert_eq!(c.components.cooldown(), 5);
    assert_eq!(
        c.components.sources[0].key.as_deref(),
        Some(public.as_str())
    );
    assert_eq!(c.component_registries[0].host, "registry.acme.com");
    // What goes to Postgres has no file paths or credentials.
    let stored = serde_json::to_string(&c.components).unwrap();
    assert!(
        !stored.contains("password_file") && !stored.contains("key_file"),
        "{stored}"
    );
    assert!(c.components.signers("ghcr.io/vendor/x").unwrap().is_some());

    std::fs::write(
        &file,
        "[components]\n[[components.sources]]\nrepository = \"ghcr.io/x/**\"\n",
    )
    .unwrap();
    let err = Config::load(Some(&file), env(&base)).err().unwrap();
    assert!(err.contains("give one of"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn log_limit_defaults_to_100_mib() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.log_limit, 100 << 20);
    let mut vars = base.to_vec();
    vars.push(("KILN_LOG_LIMIT", "1G"));
    assert_eq!(Config::load(None, env(&vars)).unwrap().log_limit, 1 << 30);
    vars.pop();
    vars.push(("KILN_LOG_LIMIT", "0"));
    assert!(Config::load(None, env(&vars)).is_err());
}

#[test]
fn job_files_limit_defaults_to_10_gib() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.job_files_limit, 10 << 30);
    let mut vars = base.to_vec();
    vars.push(("KILN_JOB_FILES_LIMIT", "500M"));
    assert_eq!(
        Config::load(None, env(&vars)).unwrap().job_files_limit,
        500 << 20
    );
    vars.pop();
    vars.push(("KILN_JOB_FILES_LIMIT", "lots"));
    assert!(Config::load(None, env(&vars)).is_err());
}

#[test]
fn org_names_the_servers_paths_use_are_refused() {
    let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
    for name in ["api", "login", "assets", "favicon.svg", "theme.js"] {
        let mut vars = base.to_vec();
        vars.push(("KILN_ORG", name));
        let e = Config::load(None, env(&vars)).err().unwrap();
        assert!(e.contains("taken by the server's own paths"), "{e}");
    }
    let mut vars = base.to_vec();
    vars.push(("KILN_ORG", "apis"));
    assert!(Config::load(None, env(&vars)).is_ok());
}

#[test]
fn auth_providers_and_server_admins() {
    let dir = std::env::temp_dir().join(format!("kiln-auth-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("okta");
    std::fs::write(&secret, "s3cret-okta\n").unwrap();
    let key = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../kiln-forge/tests/fixtures/github/test-app-key.pem"
    );
    let load = |toml: &str, extra: &[(&'static str, &str)]| {
        let file = dir.join("kiln.toml");
        std::fs::write(&file, toml).unwrap();
        let mut vars = vec![("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        vars.extend_from_slice(extra);
        Config::load(Some(&file), env(&vars))
    };
    let okta = format!(
        r#"
[auth]
server_admins = ["okta:00u1ab2c"]

[[auth.providers]]
name = "okta"
issuer = "https://example.okta.com"
client_id = "kiln"
client_secret_file = "{}"
scopes = ["groups", "openid"]
"#,
        secret.display()
    );
    let c = load(&okta, &[]).unwrap();
    let p = &c.auth.providers[0];
    assert_eq!(
        (p.name.as_str(), p.issuer.as_str(), p.client_id.as_str()),
        ("okta", "https://example.okta.com", "kiln")
    );
    assert_eq!(p.client_secret.expose_secret(), "s3cret-okta");
    assert_eq!(p.scopes, ["openid", "groups"]);
    assert_eq!(
        c.auth.server_admins,
        [IdentityRef {
            issuer: "https://example.okta.com".into(),
            subject: "00u1ab2c".into()
        }]
    );
    assert!(
        !format!("{c:?}").contains("s3cret-okta"),
        "secrets stay out of logs"
    );
    // Default scopes; the environment's admins win over the file's.
    let c = load(
        &okta.replace("scopes = [\"groups\", \"openid\"]\n", ""),
        &[("KILN_AUTH_SERVER_ADMINS", "okta:a, okta:b")],
    )
    .unwrap();
    assert_eq!(c.auth.providers[0].scopes, ["openid", "profile", "email"]);
    assert_eq!(c.auth.server_admins.len(), 2);

    // GitHub admins need GitHub sign-in, and a numeric ID.
    let github = [
        ("KILN_GITHUB_APP_ID", "123"),
        ("KILN_GITHUB_CLIENT_ID", "Iv1.abc"),
        ("KILN_GITHUB_PRIVATE_KEY_FILE", key),
        ("KILN_GITHUB_WEBHOOK_SECRET", "a-github-webhook-secret"),
    ];
    let admins = |v: &'static str| {
        let mut vars = github.to_vec();
        vars.push(("KILN_AUTH_SERVER_ADMINS", v));
        vars
    };
    let e = load("", &admins("github:42")).unwrap_err();
    assert!(e.contains("GitHub sign-in isn't set up"), "{e}");
    let mut vars = admins("github:42");
    vars.push(("KILN_GITHUB_CLIENT_SECRET", "gh-secret"));
    let c = load("", &vars).unwrap();
    assert_eq!(
        c.github.unwrap().client_secret.unwrap().expose_secret(),
        "gh-secret"
    );
    assert_eq!(c.auth.server_admins[0].issuer, "https://github.com");
    let mut vars = admins("github:octocat");
    vars.push(("KILN_GITHUB_CLIENT_SECRET", "gh-secret"));
    assert!(load("", &vars).unwrap_err().contains("numeric"));

    // Refused: unknown providers in admins, bad names, http issuers away
    // from localhost, a missing secret, duplicates, "github".
    for (toml, want) in [
        (
            okta.replace("okta:00u1ab2c", "keycloak:1"),
            "no provider named",
        ),
        (
            okta.replace("name = \"okta\"", "name = \"Okta\""),
            "lowercase",
        ),
        (
            okta.replace("name = \"okta\"", "name = \"github\""),
            "GitHub App",
        ),
        (
            okta.replace("https://example.okta.com", "http://example.okta.com"),
            "https",
        ),
        (
            okta.replace(
                &format!("client_secret_file = \"{}\"", secret.display()),
                "",
            ),
            "client_secret",
        ),
        (
            format!(
                "{okta}\n[[auth.providers]]\nname = \"okta\"\nissuer = \"https://x\"\nclient_id = \"c\"\nclient_secret = \"s\"\n"
            ),
            "two providers",
        ),
    ] {
        let e = load(&toml, &[]).unwrap_err();
        assert!(e.contains(want), "{want}: {e}");
    }
    // http is fine on the machine itself.
    load(
        &okta.replace("https://example.okta.com", "http://127.0.0.1:5556/dex"),
        &[],
    )
    .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
