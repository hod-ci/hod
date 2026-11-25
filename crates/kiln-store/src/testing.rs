//! A throwaway database per test (ADR-0008).
//!
//! Uses `KILN_TEST_DATABASE_URL` (a URL whose user may create databases) when
//! it is set. Otherwise it starts, or reuses, one Postgres container named
//! `kiln-test-postgres` through the docker CLI. Each call creates a fresh
//! database with the migrations applied. Returns `None` when neither is
//! available, so tests can skip, as the Docker tests do; with
//! `KILN_REQUIRE_DB` set it panics instead, so CI can't pass on tests that
//! never ran.
//!
//! Databases are never dropped by the test that made them. Instead, the first
//! database a test process creates also drops every `kiln_test_*` database
//! older than [`PRUNE_AFTER`] (the name's UUIDv7 holds its creation time).
//! Postgres keeps statistics for every relation in shared memory, so
//! thousands of leftover databases fill the container's `/dev/shm` and crash
//! it.
//!
//! With `KILN_DOCKER_NETWORK=host`, the container uses the host's network on
//! port 54330 instead of a published port, for machines where Docker's
//! bridge network doesn't work (the same switch as `kiln run --network`).

// Test helpers: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use sqlx::Connection;
use sqlx::postgres::PgConnection;
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::Store;

const CONTAINER: &str = "kiln-test-postgres";
const IMAGE: &str = "postgres:18";
const PASSWORD: &str = "kiln-test";
/// The container's port with `KILN_DOCKER_NETWORK=host`.
const HOST_PORT: u16 = 54330;
/// Test databases older than this are dropped. No test runs this long, so
/// a database still in use, by this process or another, is never dropped.
pub const PRUNE_AFTER: Duration = Duration::from_secs(30 * 60);
const PREFIX: &str = "kiln_test_";

/// Set once this process has pruned old databases.
static PRUNED: OnceCell<()> = OnceCell::const_new();

/// A fresh, migrated database, or `None` (with a note on stderr) when no
/// Postgres is available.
pub async fn database() -> Option<Store> {
    let store = empty_database().await?;
    store.migrate().await.expect("migrating the test database");
    Some(store)
}

/// A fresh database with only the first `n` migrations applied, for testing
/// what a later migration does to existing rows. [`Store::migrate`] applies
/// the rest.
pub async fn database_migrated_to(n: usize) -> Option<Store> {
    let store = empty_database().await?;
    let mut first = sqlx::migrate::Migrator::DEFAULT;
    first.migrations = crate::MIGRATOR.migrations[..n].to_vec().into();
    first
        .run(store.pool())
        .await
        .expect("migrating the test database");
    Some(store)
}

async fn empty_database() -> Option<Store> {
    let Some(admin) = admin_url() else {
        if std::env::var_os("KILN_REQUIRE_DB").is_some_and(|v| !v.is_empty()) {
            panic!("KILN_REQUIRE_DB is set, but there is no Postgres for tests");
        }
        eprintln!("skipping: no Postgres (set KILN_TEST_DATABASE_URL or start Docker)");
        return None;
    };
    let mut conn = connect_retrying(&admin).await;
    let c = &mut conn;
    PRUNED
        .get_or_init(|| async move {
            prune(c, SystemTime::now() - PRUNE_AFTER).await;
        })
        .await;
    let name = format!("{PREFIX}{}", Uuid::now_v7().simple());
    // The name is ours (a UUID), so formatting it into SQL is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut conn)
        .await
        .expect("creating the test database");
    let url = with_database(&admin, &name);
    let store = Store::connect(&url)
        .await
        .expect("connecting to the test database");
    Some(store)
}

/// A URL for the `postgres` database of the test Postgres, whose user may
/// create and drop databases: `KILN_TEST_DATABASE_URL`, or the shared
/// container's, starting it if needed. `None` when neither is available.
pub fn admin_url() -> Option<String> {
    match std::env::var("KILN_TEST_DATABASE_URL") {
        Ok(url) if !url.is_empty() => Some(url),
        _ => container_url(),
    }
}

/// Drops the test databases created before `before` (by the time in their
/// name) on the Postgres at `admin_url`, and returns how many it dropped.
pub async fn prune_databases(admin_url: &str, before: SystemTime) -> usize {
    let mut conn = connect_retrying(admin_url).await;
    prune(&mut conn, before).await
}

async fn prune(conn: &mut PgConnection, before: SystemTime) -> usize {
    let names: Vec<String> =
        match sqlx::query_scalar("SELECT datname FROM pg_database WHERE starts_with(datname, $1)")
            .bind(PREFIX)
            .fetch_all(&mut *conn)
            .await
        {
            Ok(names) => names,
            Err(e) => {
                eprintln!("listing old test databases: {e}");
                return 0;
            }
        };
    let before = before
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let mut dropped = 0;
    for name in names {
        // Only names that parse as a UUIDv7 are ours; anything else is left alone.
        let Some(created) = name
            .strip_prefix(PREFIX)
            .and_then(|id| Uuid::try_parse(id).ok())
            .and_then(|id| id.get_timestamp())
            .map(|t| {
                let (secs, nanos) = t.to_unix();
                Duration::new(secs, nanos)
            })
        else {
            continue;
        };
        if created >= before {
            continue;
        }
        // Formatting the name into SQL is safe: it is the prefix and a UUID.
        // Another process may be dropping the same database: then this
        // fails, or does nothing, and the database is gone either way.
        let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        match sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *conn)
            .await
        {
            Ok(_) => dropped += 1,
            Err(e) => eprintln!("dropping old test database {name}: {e}"),
        }
    }
    dropped
}

/// The URL of the shared test container, starting it if needed.
fn container_url() -> Option<String> {
    let docker_ok = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !docker_ok {
        return None;
    }
    let host_network = std::env::var("KILN_DOCKER_NETWORK").is_ok_and(|n| n == "host");
    let running = docker(&["inspect", "--format", "{{.State.Running}}", CONTAINER]);
    match running.as_deref() {
        Some("true") => {}
        Some(_) => {
            docker(&["start", CONTAINER])?;
        }
        None => {
            // Another test process may start it at the same moment; then
            // this fails on the name and the container exists anyway.
            let password = format!("POSTGRES_PASSWORD={PASSWORD}");
            let pgport = format!("PGPORT={HOST_PORT}");
            let mut args = vec![
                "run",
                "--detach",
                "--name",
                CONTAINER,
                "--label",
                "dev.kiln.test=true",
                "--env",
                &password,
                // Headroom for Postgres's shared memory; pruning keeps the
                // number of databases down.
                "--shm-size",
                "512m",
            ];
            if host_network {
                args.extend(["--network", "host", "--env", &pgport, IMAGE]);
                args.extend(["-c", "listen_addresses=127.0.0.1"]);
            } else {
                args.extend(["--publish", "127.0.0.1::5432", IMAGE]);
            }
            let _ = docker(&args);
        }
    }
    // When another test process won the race to create it, the container
    // may not be running yet: its `docker run` can still be pulling the
    // image, which takes a while in a job's fresh Docker daemon.
    let start = Instant::now();
    while docker(&["inspect", "--format", "{{.State.Running}}", CONTAINER]).as_deref()
        != Some("true")
    {
        if start.elapsed() > Duration::from_secs(300) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if host_network {
        return Some(format!(
            "postgres://postgres:{PASSWORD}@127.0.0.1:{HOST_PORT}/postgres"
        ));
    }
    let port = docker(&["port", CONTAINER, "5432/tcp"])?;
    let addr = port.lines().next()?.trim().to_string();
    Some(format!("postgres://postgres:{PASSWORD}@{addr}/postgres"))
}

fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Connects, waiting up to 2 minutes for a container that is still starting
/// (or recovering from a crash, which can take longer than 30 s).
async fn connect_retrying(url: &str) -> PgConnection {
    let start = Instant::now();
    loop {
        match PgConnection::connect(url).await {
            Ok(c) => return c,
            Err(_) if start.elapsed() < Duration::from_secs(120) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("connecting to the test Postgres at {url}: {e}"),
        }
    }
}

/// `url` with its database replaced by `name`.
fn with_database(url: &str, name: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    let query = url.strip_prefix(base).unwrap_or("");
    let root = base.rsplit_once('/').map_or(base, |(r, _)| r);
    format!("{root}/{name}{query}")
}
