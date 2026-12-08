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
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.database, hod_store::DbSettings::default());
    let mut vars = base.to_vec();
    vars.extend_from_slice(&[
        ("HOD_DATABASE_MAX_CONNECTIONS", "40"),
        ("HOD_DATABASE_STATEMENT_TIMEOUT", "2m"),
        ("HOD_DATABASE_LOCK_TIMEOUT", "5s"),
    ]);
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(
        c.database,
        hod_store::DbSettings {
            max_connections: 40,
            statement_timeout: std::time::Duration::from_secs(120),
            lock_timeout: std::time::Duration::from_secs(5),
        }
    );
    let mut vars = base.to_vec();
    vars.push(("HOD_DATABASE_MAX_CONNECTIONS", "2"));
    assert!(
        Config::load(None, env(&vars)).is_err(),
        "too few connections"
    );
}

#[test]
fn cache_limits_have_defaults_and_take_sizes() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.cache_scope_limit, 10 << 30);
    assert_eq!(c.cache_keep_days, 7);
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[
        ("HOD_CACHE_SCOPE_LIMIT", "500M"),
        ("HOD_CACHE_KEEP_DAYS", "3"),
    ])
    .unwrap();
    assert_eq!(c.cache_scope_limit, 500 << 20);
    assert_eq!(c.cache_keep_days, 3);
    assert_eq!(
        with(&[("HOD_CACHE_SCOPE_LIMIT", "4096")])
            .unwrap()
            .cache_scope_limit,
        4096
    );
    for bad in ["G", "-1G", "0", "1.5G", "99999999999T"] {
        assert!(with(&[("HOD_CACHE_SCOPE_LIMIT", bad)]).is_err(), "{bad:?}");
    }
    assert!(with(&[("HOD_CACHE_KEEP_DAYS", "0")]).is_err());
}

#[test]
fn job_timeouts_have_defaults_and_take_durations() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.job_timeout, std::time::Duration::from_secs(6 * 3600));
    assert_eq!(c.max_job_timeout, None);
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[("HOD_JOB_TIMEOUT", "1h"), ("HOD_MAX_JOB_TIMEOUT", "2d")]).unwrap();
    assert_eq!(c.job_timeout, std::time::Duration::from_secs(3600));
    assert_eq!(
        c.max_job_timeout,
        Some(std::time::Duration::from_secs(2 * 86400))
    );
    assert!(with(&[("HOD_JOB_TIMEOUT", "60")]).is_err());
    assert!(
        with(&[("HOD_MAX_JOB_TIMEOUT", "1h")]).is_err(),
        "shorter than 6h"
    );
}

#[test]
fn runner_forget_defaults_to_14_days_and_is_at_least_the_offline_time() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.runner_forget, std::time::Duration::from_secs(14 * 86400));
    let with = |v: &'static str| {
        let mut vars = base.to_vec();
        vars.push(("HOD_RUNNER_FORGET", v));
        Config::load(None, env(&vars))
    };
    assert_eq!(
        with("1h").unwrap().runner_forget,
        std::time::Duration::from_secs(3600)
    );
    let short = with("5m").unwrap_err();
    assert!(short.contains("at least 10m"), "{short}");
    let long = with("100000d").unwrap_err();
    assert!(long.contains("at most 3650d"), "{long}");
}

#[test]
fn shutdown_timeout_defaults_to_25_seconds() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.shutdown_timeout, std::time::Duration::from_secs(25));
    let mut vars = base.to_vec();
    vars.push(("HOD_SHUTDOWN_TIMEOUT", "1m"));
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(c.shutdown_timeout, std::time::Duration::from_secs(60));
    vars.pop();
    vars.push(("HOD_SHUTDOWN_TIMEOUT", "0s"));
    assert!(Config::load(None, env(&vars)).is_err(), "at least 1s");
}

#[test]
fn hsts_max_age_defaults_to_a_year_takes_zero_and_comes_from_the_file() {
    use std::time::Duration;
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.hsts_max_age, Duration::from_secs(31_536_000));
    for (v, want) in [
        ("0", Duration::ZERO),
        ("730d", Duration::from_secs(730 * 86_400)),
        ("30d", Duration::from_secs(30 * 86_400)),
        ("1d12h", Duration::from_secs(36 * 3600)),
    ] {
        let mut vars = base.to_vec();
        vars.push(("HOD_HSTS_MAX_AGE", v));
        assert_eq!(
            Config::load(None, env(&vars)).unwrap().hsts_max_age,
            want,
            "{v}"
        );
    }
    for v in ["1y", "0s", "soon"] {
        let mut vars = base.to_vec();
        vars.push(("HOD_HSTS_MAX_AGE", v));
        let e = Config::load(None, env(&vars)).expect_err(v);
        assert!(e.contains("HOD_HSTS_MAX_AGE"), "{v}: {e}");
    }

    let dir = std::env::temp_dir().join(format!("hod-config-hsts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(
        &file,
        format!("database_url = \"x\"\nadmin_token = \"{TOKEN}\"\nhsts_max_age = \"0\"\n"),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&[])).unwrap();
    assert_eq!(c.hsts_max_age, Duration::ZERO);
    let c = Config::load(Some(&file), env(&[("HOD_HSTS_MAX_AGE", "1d")])).unwrap();
    assert_eq!(
        c.hsts_max_age,
        Duration::from_secs(86_400),
        "the environment wins"
    );
    for (line, want) in [
        ("hsts_max_age = 0", Some(Duration::ZERO)),
        (
            "hsts_max_age = \"30d\"",
            Some(Duration::from_secs(30 * 86_400)),
        ),
        ("hsts_max_age = 5", None),
    ] {
        std::fs::write(
            &file,
            format!("database_url = \"x\"\nadmin_token = \"{TOKEN}\"\n{line}\n"),
        )
        .unwrap();
        let c = Config::load(Some(&file), env(&[])).map(|c| c.hsts_max_age);
        assert_eq!(c.ok(), want, "{line}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn limits_have_defaults_and_take_numbers_and_durations() {
    use crate::limits::Limits;
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    let d = Limits::default();
    assert_eq!(c.limits.max_connections, 4096);
    assert_eq!(c.limits.request_timeout, std::time::Duration::from_secs(30));
    assert_eq!(
        (
            c.limits.max_requests,
            c.limits.max_runner_requests,
            c.limits.max_webhook_requests
        ),
        (256, 512, 64)
    );
    assert_eq!(c.limits.header_read, d.header_read, "constants untouched");
    let mut vars = base.to_vec();
    vars.extend([
        ("HOD_MAX_CONNECTIONS", "10"),
        ("HOD_REQUEST_TIMEOUT", "1m"),
        ("HOD_MAX_REQUESTS", "11"),
        ("HOD_MAX_RUNNER_REQUESTS", "12"),
        ("HOD_MAX_WEBHOOK_REQUESTS", "13"),
    ]);
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(c.limits.max_connections, 10);
    assert_eq!(c.limits.request_timeout, std::time::Duration::from_secs(60));
    assert_eq!(
        (
            c.limits.max_requests,
            c.limits.max_runner_requests,
            c.limits.max_webhook_requests
        ),
        (11, 12, 13)
    );
    for (name, bad) in [
        ("HOD_MAX_CONNECTIONS", "0"),
        ("HOD_MAX_REQUESTS", "many"),
        ("HOD_MAX_RUNNER_REQUESTS", "-1"),
        ("HOD_MAX_WEBHOOK_REQUESTS", "1.5"),
        ("HOD_MAX_CONNECTIONS", "18446744073709551615"),
        ("HOD_REQUEST_TIMEOUT", "0s"),
    ] {
        let mut vars = base.to_vec();
        vars.push((name, bad));
        let e = Config::load(None, env(&vars)).unwrap_err();
        assert!(e.contains(name), "{name}={bad}: {e}");
    }
}

#[test]
fn limits_come_from_the_file_and_the_environment_wins() {
    let dir = std::env::temp_dir().join(format!("hod-config-limits-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(
        &file,
        format!(
            "database_url = \"x\"\nadmin_token = \"{TOKEN}\"\nmax_connections = 100\n\
             request_timeout = \"5s\"\nmax_requests = 7\nmax_runner_requests = 8\n\
             max_webhook_requests = 9\n"
        ),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&[("HOD_MAX_REQUESTS", "70")])).unwrap();
    assert_eq!(c.limits.max_connections, 100);
    assert_eq!(c.limits.request_timeout, std::time::Duration::from_secs(5));
    assert_eq!(c.limits.max_requests, 70);
    assert_eq!(c.limits.max_runner_requests, 8);
    assert_eq!(c.limits.max_webhook_requests, 9);
    std::fs::write(
        &file,
        format!("database_url = \"x\"\nadmin_token = \"{TOKEN}\"\nmax_connections = 0\n"),
    )
    .unwrap();
    assert!(Config::load(Some(&file), env(&[])).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rate_limits_have_defaults_take_zero_and_come_from_the_file() {
    use crate::limits::rate::RateLimits;
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(
        c.limits.rate,
        RateLimits {
            sign_in: 10,
            anonymous: 300,
            caller: 1200,
            git: 120
        }
    );
    let mut vars = base.to_vec();
    vars.extend([
        ("HOD_RATE_LIMIT_SIGN_IN", "0"),
        ("HOD_RATE_LIMIT_ANONYMOUS", "1"),
        ("HOD_RATE_LIMIT_CALLER", "2"),
        ("HOD_RATE_LIMIT_GIT", "3"),
    ]);
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(
        c.limits.rate,
        RateLimits {
            sign_in: 0,
            anonymous: 1,
            caller: 2,
            git: 3
        }
    );
    for (name, bad) in [
        ("HOD_RATE_LIMIT_SIGN_IN", "-1"),
        ("HOD_RATE_LIMIT_ANONYMOUS", "lots"),
        ("HOD_RATE_LIMIT_CALLER", "1.5"),
        ("HOD_RATE_LIMIT_GIT", "4294967296"),
    ] {
        let mut vars = base.to_vec();
        vars.push((name, bad));
        let e = Config::load(None, env(&vars)).unwrap_err();
        assert!(e.contains(name), "{name}={bad}: {e}");
    }

    let dir = std::env::temp_dir().join(format!("hod-config-rates-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(
        &file,
        format!(
            "database_url = \"x\"\nadmin_token = \"{TOKEN}\"\nrate_limit_sign_in = 5\n\
             rate_limit_git = 0\n"
        ),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&[("HOD_RATE_LIMIT_GIT", "7")])).unwrap();
    assert_eq!((c.limits.rate.sign_in, c.limits.rate.git), (5, 7));
    assert_eq!(c.limits.rate.caller, 1200);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stream_caps_have_defaults_take_zero_and_come_from_the_file() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let caps = |c: &Config| {
        (
            c.limits.max_streams,
            c.limits.max_streams_per_user,
            c.limits.max_streams_per_address,
        )
    };
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(caps(&c), (1024, 64, 32));
    let mut vars = base.to_vec();
    vars.extend([
        ("HOD_MAX_STREAMS", "0"),
        ("HOD_MAX_STREAMS_PER_USER", "1"),
        ("HOD_MAX_STREAMS_PER_ADDRESS", "2"),
    ]);
    let c = Config::load(None, env(&vars)).unwrap();
    assert_eq!(caps(&c), (0, 1, 2));
    for (name, bad) in [
        ("HOD_MAX_STREAMS", "-1"),
        ("HOD_MAX_STREAMS_PER_USER", "lots"),
        ("HOD_MAX_STREAMS_PER_ADDRESS", "1.5"),
    ] {
        let mut vars = base.to_vec();
        vars.push((name, bad));
        let e = Config::load(None, env(&vars)).unwrap_err();
        assert!(e.contains(name), "{name}={bad}: {e}");
    }

    let dir = std::env::temp_dir().join(format!("hod-config-streams-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(
        &file,
        format!(
            "database_url = \"x\"\nadmin_token = \"{TOKEN}\"\nmax_streams_per_user = 5\n\
             max_streams = 9\n"
        ),
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&[("HOD_MAX_STREAMS", "7")])).unwrap();
    assert_eq!(caps(&c), (7, 5, 32));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn secrets_stay_out_of_debug_output() {
    const RUNNER: &str = "a-runner-token-of-32-characters!!";
    let c = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "postgres://hod:db-password@db/hod"),
            ("HOD_ADMIN_TOKEN", TOKEN),
            ("HOD_RUNNER_TOKEN", RUNNER),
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
            ("HOD_ADMIN_TOKEN", TOKEN),
        ]),
    )
    .unwrap();
    assert_eq!(c.listen.to_string(), "0.0.0.0:8080");
    assert_eq!(c.public_url, "http://localhost:8080");
    assert_eq!(c.storage, "file:///var/lib/hod/blobs");
    assert_eq!(c.org, "default");
    assert_eq!(c.git_protocols, ["https"]);
}

#[test]
fn environment_wins_over_the_file() {
    let dir = std::env::temp_dir().join(format!("hod-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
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
    let e = Config::load(None, env(&[("HOD_ADMIN_TOKEN", TOKEN)])).unwrap_err();
    assert!(
        e.contains("DATABASE_URL") && e.contains("docker compose"),
        "{e}"
    );
    let e = Config::load(None, env(&[("DATABASE_URL", "postgres://db")])).unwrap_err();
    assert!(e.contains("HOD_ADMIN_TOKEN"), "{e}");
    let e = Config::load(
        None,
        env(&[("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", "short")]),
    )
    .unwrap_err();
    assert!(e.contains("32 characters"), "{e}");
    let e = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "x"),
            ("HOD_ADMIN_TOKEN", TOKEN),
            ("HOD_GIT_PROTOCOLS", "https,ext"),
        ]),
    )
    .unwrap_err();
    assert!(e.contains("\"ext\""), "{e}");
    let e = Config::load(
        None,
        env(&[
            ("DATABASE_URL", "x"),
            ("HOD_ADMIN_TOKEN", TOKEN),
            ("HOD_RUNNER_TOKEN", "short"),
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
        "/../hod-forge/tests/fixtures/github/test-app-key.pem"
    );
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().github.is_none());
    let c = with(&[
        ("HOD_GITHUB_APP_ID", "123"),
        ("HOD_GITHUB_CLIENT_ID", "Iv1.abc"),
        ("HOD_GITHUB_PRIVATE_KEY_FILE", key),
        ("HOD_GITHUB_WEBHOOK_SECRET", SECRET),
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
    assert!(hod_forge::GitHub::new(&g).is_ok());
    let debug = format!("{g:?}");
    assert!(
        !debug.contains(SECRET) && !debug.contains("PRIVATE"),
        "secrets stay out of logs: {debug}"
    );
    let e = with(&[("HOD_GITHUB_APP_ID", "123")]).unwrap_err();
    assert!(e.contains("all of"), "{e}");
    let e = with(&[
        ("HOD_GITHUB_APP_ID", "123"),
        ("HOD_GITHUB_PRIVATE_KEY_FILE", "/nonexistent/key.pem"),
        ("HOD_GITHUB_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap_err();
    assert!(e.contains("/nonexistent/key.pem"), "{e}");
    let e = with(&[
        ("HOD_GITHUB_APP_ID", "123"),
        ("HOD_GITHUB_PRIVATE_KEY", "pem"),
        ("HOD_GITHUB_WEBHOOK_SECRET", "short"),
    ])
    .unwrap_err();
    assert!(e.contains("at least 20"), "{e}");
    let c = with(&[
        ("HOD_GITHUB_APP_ID", "123"),
        ("HOD_GITHUB_CLIENT_ID", "Iv1.abc"),
        ("HOD_GITHUB_PRIVATE_KEY_FILE", key),
        ("HOD_GITHUB_WEBHOOK_SECRET", SECRET),
        ("HOD_GITHUB_URL", "https://ghe.test/"),
    ])
    .unwrap();
    assert_eq!(c.github.unwrap().url.as_str(), "https://ghe.test");
}

#[test]
fn forge_urls_are_http_and_a_git_protocol() {
    let https = ["https".to_string()];
    let url = forge_url("HOD_X_URL", "https://forge.test//", &https).unwrap();
    assert_eq!(url, "https://forge.test");
    let e = forge_url("HOD_X_URL", "not a url", &https).unwrap_err();
    assert!(e.starts_with("HOD_X_URL=not a url: "), "{e}");
    let e = forge_url("HOD_X_URL", "ftp://forge.test", &https).unwrap_err();
    assert_eq!(e, "HOD_X_URL=ftp://forge.test: want an http or https URL");
    let e = forge_url("HOD_X_URL", "http://forge.test", &https).unwrap_err();
    assert!(
        e.starts_with(
            "HOD_X_URL is http://forge.test, but HOD_GIT_PROTOCOLS doesn't allow \"http\""
        ),
        "{e}"
    );
}

#[test]
fn forgejo() {
    const SECRET: &str = "a-webhook-secret-of-32-characters!";
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().forgejo.is_none());
    let c = with(&[
        ("HOD_FORGEJO_URL", "https://forge.test/"),
        ("HOD_FORGEJO_TOKEN", "tok"),
        ("HOD_FORGEJO_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap();
    let f = c.forgejo.unwrap();
    assert_eq!(f.url, "https://forge.test");
    assert!(
        !format!("{f:?}").contains(SECRET),
        "secrets stay out of logs"
    );
    let e = with(&[("HOD_FORGEJO_URL", "https://forge.test")]).unwrap_err();
    assert!(e.contains("all of"), "{e}");
    let e = with(&[
        ("HOD_FORGEJO_URL", "http://forge.test"),
        ("HOD_FORGEJO_TOKEN", "tok"),
        ("HOD_FORGEJO_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap_err();
    assert!(e.contains("HOD_GIT_PROTOCOLS"), "{e}");
    let e = with(&[
        ("HOD_FORGEJO_URL", "https://forge.test"),
        ("HOD_FORGEJO_TOKEN", "tok"),
        ("HOD_FORGEJO_WEBHOOK_SECRET", "short"),
    ])
    .unwrap_err();
    assert!(e.contains("32 characters"), "{e}");
}

#[test]
fn gitlab() {
    const SECRET: &str = "a-webhook-secret-of-32-characters!";
    // whsec_ and 32 bytes, base64.
    const SIGNING: &str = "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert!(with(&[]).unwrap().gitlab.is_none());
    let g = with(&[
        ("HOD_GITLAB_URL", "https://gitlab.test/"),
        ("HOD_GITLAB_TOKEN", "glpat-x"),
        ("HOD_GITLAB_SIGNING_TOKEN", SIGNING),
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
        ("HOD_GITLAB_URL", "https://gitlab.test"),
        ("HOD_GITLAB_TOKEN", "glpat-x"),
        ("HOD_GITLAB_WEBHOOK_SECRET", SECRET),
    ])
    .unwrap()
    .gitlab
    .unwrap();
    assert!(g.webhook_secret.is_some() && g.signing_token.is_none());

    for (vars, want) in [
        (
            &[
                ("HOD_GITLAB_URL", "https://gitlab.test"),
                ("HOD_GITLAB_TOKEN", "t"),
            ][..],
            "HOD_GITLAB_SIGNING_TOKEN or",
        ),
        (
            &[
                ("HOD_GITLAB_URL", "http://gitlab.test"),
                ("HOD_GITLAB_TOKEN", "t"),
                ("HOD_GITLAB_SIGNING_TOKEN", SIGNING),
            ][..],
            "HOD_GIT_PROTOCOLS",
        ),
        (
            &[
                ("HOD_GITLAB_URL", "https://gitlab.test"),
                ("HOD_GITLAB_TOKEN", "t"),
                ("HOD_GITLAB_WEBHOOK_SECRET", "short"),
            ][..],
            "32 characters",
        ),
        (
            &[
                ("HOD_GITLAB_URL", "https://gitlab.test"),
                ("HOD_GITLAB_TOKEN", "t"),
                ("HOD_GITLAB_SIGNING_TOKEN", "nope"),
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
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.secrets_key_file, None);
    assert!(c.secrets_old_key_files.is_empty());
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let c = with(&[
        ("HOD_SECRETS_KEY_FILE", "/run/credentials/hod/new.key"),
        ("HOD_SECRETS_OLD_KEY_FILES", "/k/a.key, /k/b.key,"),
    ])
    .unwrap();
    assert_eq!(
        c.secrets_key_file.as_deref(),
        Some(Path::new("/run/credentials/hod/new.key"))
    );
    assert_eq!(
        c.secrets_old_key_files,
        [Path::new("/k/a.key"), Path::new("/k/b.key")]
    );
    // Old keys only open; something has to seal.
    let err = with(&[("HOD_SECRETS_OLD_KEY_FILES", "/k/a.key")]).unwrap_err();
    assert!(err.contains("HOD_SECRETS_KEY_FILE"), "{err}");

    let dir = std::env::temp_dir().join(format!("hod-config-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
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
        ("HOD_ADMIN_TOKEN", TOKEN),
        ("HOD_PUBLIC_URL", "https://hod.example.com/"),
    ];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    assert_eq!(
        with(&[]).unwrap().oidc_issuer_url,
        "https://hod.example.com"
    );
    let c = with(&[("HOD_OIDC_ISSUER_URL", "https://oidc.example.com/hod/")]).unwrap();
    assert_eq!(
        c.oidc_issuer_url, "https://oidc.example.com/hod",
        "no trailing slash"
    );
    for bad in ["ftp://x", "https://x/?a=1", "https://x/#f", "not a url"] {
        let err = with(&[("HOD_OIDC_ISSUER_URL", bad)]).unwrap_err();
        assert!(err.contains("HOD_OIDC_ISSUER_URL"), "{bad}: {err}");
    }

    let dir = std::env::temp_dir().join(format!("hod-config-oidc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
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
        ("HOD_ADMIN_TOKEN", "an-admin-token-of-32-characters-or-more"),
    ];
    let dir = std::env::temp_dir().join(format!("hod-config-components-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pem = hod_oci::SigningKey::generate().unwrap();
    let public = hod_oci::SigningKey::from_pem(&pem)
        .unwrap()
        .public_pem()
        .unwrap();
    std::fs::write(dir.join("vendor.pub"), &public).unwrap();
    let file = dir.join("hod-server.toml");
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
username = "hod"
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
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.log_limit, 100 << 20);
    let mut vars = base.to_vec();
    vars.push(("HOD_LOG_LIMIT", "1G"));
    assert_eq!(Config::load(None, env(&vars)).unwrap().log_limit, 1 << 30);
    vars.pop();
    vars.push(("HOD_LOG_LIMIT", "0"));
    assert!(Config::load(None, env(&vars)).is_err());
}

#[test]
fn job_files_limit_defaults_to_10_gib() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let c = Config::load(None, env(&base)).unwrap();
    assert_eq!(c.job_files_limit, 10 << 30);
    let mut vars = base.to_vec();
    vars.push(("HOD_JOB_FILES_LIMIT", "500M"));
    assert_eq!(
        Config::load(None, env(&vars)).unwrap().job_files_limit,
        500 << 20
    );
    vars.pop();
    vars.push(("HOD_JOB_FILES_LIMIT", "lots"));
    assert!(Config::load(None, env(&vars)).is_err());
}

#[test]
fn org_names_the_servers_paths_use_are_refused() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    for name in ["api", "login", "assets", "favicon.svg", "theme.js"] {
        let mut vars = base.to_vec();
        vars.push(("HOD_ORG", name));
        let e = Config::load(None, env(&vars)).err().unwrap();
        assert!(e.contains("taken by the server's own paths"), "{e}");
    }
    let mut vars = base.to_vec();
    vars.push(("HOD_ORG", "apis"));
    assert!(Config::load(None, env(&vars)).is_ok());
}

#[test]
fn auth_providers_and_server_admins() {
    let dir = std::env::temp_dir().join(format!("hod-auth-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("okta");
    std::fs::write(&secret, "s3cret-okta\n").unwrap();
    let key = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../hod-forge/tests/fixtures/github/test-app-key.pem"
    );
    let load = |toml: &str, extra: &[(&'static str, &str)]| {
        let file = dir.join("hod.toml");
        std::fs::write(&file, toml).unwrap();
        let mut vars = vec![("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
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
client_id = "hod"
client_secret_file = "{}"
scopes = ["groups", "openid"]
"#,
        secret.display()
    );
    let c = load(&okta, &[]).unwrap();
    let p = &c.auth.providers[0];
    assert_eq!(
        (p.name.as_str(), p.issuer.as_str(), p.client_id.as_str()),
        ("okta", "https://example.okta.com", "hod")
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
        &[("HOD_AUTH_SERVER_ADMINS", "okta:a, okta:b")],
    )
    .unwrap();
    assert_eq!(c.auth.providers[0].scopes, ["openid", "profile", "email"]);
    assert_eq!(c.auth.server_admins.len(), 2);

    // GitHub admins need GitHub sign-in, and a numeric ID.
    let github = [
        ("HOD_GITHUB_APP_ID", "123"),
        ("HOD_GITHUB_CLIENT_ID", "Iv1.abc"),
        ("HOD_GITHUB_PRIVATE_KEY_FILE", key),
        ("HOD_GITHUB_WEBHOOK_SECRET", "a-github-webhook-secret"),
    ];
    let admins = |v: &'static str| {
        let mut vars = github.to_vec();
        vars.push(("HOD_AUTH_SERVER_ADMINS", v));
        vars
    };
    let e = load("", &admins("github:42")).unwrap_err();
    assert!(e.contains("GitHub sign-in isn't set up"), "{e}");
    let mut vars = admins("github:42");
    vars.push(("HOD_GITHUB_CLIENT_SECRET", "gh-secret"));
    let c = load("", &vars).unwrap();
    assert_eq!(
        c.github.unwrap().client_secret.unwrap().expose_secret(),
        "gh-secret"
    );
    assert_eq!(c.auth.server_admins[0].issuer, "https://github.com");
    let mut vars = admins("github:octocat");
    vars.push(("HOD_GITHUB_CLIENT_SECRET", "gh-secret"));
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

#[test]
fn trusted_proxies_and_the_client_ip_header() {
    use crate::client_ip::{ClientIpConfig, Source};
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();

    let c = with(&[]).unwrap();
    assert_eq!(c.client_ip, ClientIpConfig::default(), "nothing trusted");

    let c = with(&[("HOD_TRUSTED_PROXIES", "10.0.0.1, 192.168.0.0/16,")]).unwrap();
    assert!(c.client_ip.proxies.contains(ip("10.0.0.1")));
    assert!(c.client_ip.proxies.contains(ip("192.168.7.7")));
    assert!(!c.client_ip.proxies.contains(ip("10.0.0.2")));
    assert_eq!(c.client_ip.source, Source::XForwardedFor);

    let c = with(&[
        ("HOD_TRUSTED_PROXIES", "private_ranges"),
        ("HOD_CLIENT_IP_HEADER", "CF-Connecting-IP"),
    ])
    .unwrap();
    assert!(c.client_ip.proxies.contains(ip("172.17.0.2")));
    assert_eq!(c.client_ip.source.name(), "cf-connecting-ip");

    let err = with(&[("HOD_TRUSTED_PROXIES", "10.0.0.1,proxy.internal")]).unwrap_err();
    assert!(
        err.contains("HOD_TRUSTED_PROXIES") && err.contains("proxy.internal"),
        "{err}"
    );
    let err = with(&[("HOD_CLIENT_IP_HEADER", "X-Real-IP")]).unwrap_err();
    assert!(err.contains("no proxy is trusted"), "{err}");
    let err = with(&[
        ("HOD_TRUSTED_PROXIES", "10.0.0.1"),
        ("HOD_CLIENT_IP_HEADER", "bad header"),
    ])
    .unwrap_err();
    assert!(err.contains("HOD_CLIENT_IP_HEADER"), "{err}");

    let dir = std::env::temp_dir().join(format!("hod-config-client-ip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(
        &file,
        "trusted_proxies = [\"10.0.0.0/8\"]\nclient_ip_header = \"X-Real-IP\"\n",
    )
    .unwrap();
    let c = Config::load(Some(&file), env(&base)).unwrap();
    assert!(c.client_ip.proxies.contains(ip("10.9.9.9")));
    assert_eq!(c.client_ip.source.name(), "x-real-ip");
    // The variable wins over the file.
    let mut vars = base.to_vec();
    vars.push(("HOD_TRUSTED_PROXIES", "127.0.0.1"));
    let c = Config::load(Some(&file), env(&vars)).unwrap();
    assert!(!c.client_ip.proxies.contains(ip("10.9.9.9")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn outbound_allow_is_empty_by_default_and_takes_cidrs_names_and_private_ranges() {
    let base = [("DATABASE_URL", "x"), ("HOD_ADMIN_TOKEN", TOKEN)];
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut vars = base.to_vec();
        vars.extend_from_slice(extra);
        Config::load(None, env(&vars))
    };
    let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();

    let c = with(&[]).unwrap();
    assert!(c.outbound_allow.is_empty());
    assert!(!c.outbound_allow.allows_addr(ip("10.1.2.3")));

    let c = with(&[("HOD_OUTBOUND_ALLOW", "10.1.0.0/16, git.lan,, 192.168.1.5")]).unwrap();
    assert!(c.outbound_allow.allows_addr(ip("10.1.2.3")));
    assert!(!c.outbound_allow.allows_addr(ip("10.2.0.1")));
    assert!(c.outbound_allow.allows_addr(ip("192.168.1.5")));
    assert!(c.outbound_allow.allows_host("git.lan"));

    let c = with(&[("HOD_OUTBOUND_ALLOW", "private_ranges")]).unwrap();
    assert!(c.outbound_allow.allows_addr(ip("172.20.0.2")));
    assert!(!c.outbound_allow.allows_addr(ip("169.254.169.254")));

    let err = with(&[("HOD_OUTBOUND_ALLOW", "10.0.0.0/8,*.lan")]).unwrap_err();
    assert!(
        err.contains("HOD_OUTBOUND_ALLOW") && err.contains("*.lan"),
        "{err}"
    );

    let dir = std::env::temp_dir().join(format!("hod-config-outbound-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hod-server.toml");
    std::fs::write(&file, "outbound_allow = [\"10.0.0.0/8\", \"git.lan\"]\n").unwrap();
    let c = Config::load(Some(&file), env(&base)).unwrap();
    assert!(c.outbound_allow.allows_addr(ip("10.9.9.9")));
    assert!(c.outbound_allow.allows_host("git.lan"));
    // The variable wins over the file.
    let mut vars = base.to_vec();
    vars.push(("HOD_OUTBOUND_ALLOW", "127.0.0.1"));
    let c = Config::load(Some(&file), env(&vars)).unwrap();
    assert!(!c.outbound_allow.allows_addr(ip("10.9.9.9")));
    let _ = std::fs::remove_dir_all(dir);

    // The proxies' own names pass the resolver: with a proxy, it decides.
    let c = with(&[
        ("HTTPS_PROXY", "http://Proxy.Corp:3128"),
        ("http_proxy", "egress.lan:8080"),
        ("ALL_PROXY", "socks5://10.0.0.9:1080"),
    ])
    .unwrap();
    assert!(c.outbound_allow.allows_host("proxy.corp"));
    assert!(c.outbound_allow.allows_host("egress.lan"));
    assert!(
        !c.outbound_allow.allows_addr(ip("10.0.0.9")),
        "literals skip the resolver"
    );
}
