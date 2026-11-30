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
//! A fresh database is a copy of a template (`CREATE DATABASE … TEMPLATE`),
//! migrated once for each set of migrations, so tests don't each run the
//! migrations again. The container runs with `fsync`, `synchronous_commit`
//! and `full_page_writes` off: a test database never needs to survive a
//! crash (docs/design/testing.md, section 4).
//!
//! Databases are never dropped by the test that made them. Instead, the first
//! database a test process creates also drops every `kiln_test_*` database
//! older than [`PRUNE_AFTER`] (the name's UUIDv7 holds its creation time),
//! unless another process is pruning at that moment: nextest runs every test
//! in its own process, and a run's first tests would otherwise all drop the
//! same databases at once. Postgres keeps statistics for every relation in
//! shared memory, so thousands of leftover databases fill the container's
//! `/dev/shm` and crash it.
//!
//! With `KILN_DOCKER_NETWORK=host`, the container uses the host's network on
//! port 54330 instead of a published port, for machines where Docker's
//! bridge network doesn't work (the same switch as `kiln local run --network`).
//! The switch only matters when a test makes the container: tests connect
//! the way the running container was made, so runs with and without it can
//! share one.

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
/// Templates are named this and a hash of the migrations.
const TEMPLATE_PREFIX: &str = "kiln_tmpl_";
/// The container's settings, in its `dev.kiln.test.config` label. A
/// container with another value (or none) was made by older code, and is
/// replaced. Bump it when the `docker run` arguments change.
const CONFIG: &str = "2";
/// The advisory lock keys, on the `postgres` database: building a template,
/// and pruning.
const TEMPLATE_LOCK: i64 = 0x6b69_6c6e_0001;
const PRUNE_LOCK: i64 = 0x6b69_6c6e_0002;

/// Set once this process has pruned old databases.
static PRUNED: OnceCell<()> = OnceCell::const_new();

/// A fresh, migrated database, or `None` (with a note on stderr) when no
/// Postgres is available.
pub async fn database() -> Option<Store> {
    database_with_clock(crate::Clock::system()).await
}

/// As [`database`], with queries reading the time from `clock`.
pub async fn database_with_clock(clock: crate::Clock) -> Option<Store> {
    let admin = admin_or_skip()?;
    let mut conn = connect_retrying(&admin).await;
    prune_once(&mut conn).await;
    let template = template(&mut conn, &admin).await;
    let name = format!("{PREFIX}{}", Uuid::now_v7().simple());
    // Both names are ours (a prefix and hex), so formatting them into SQL is
    // safe.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE {name} TEMPLATE {template}"
    )))
    .execute(&mut conn)
    .await
    .expect("creating the test database");
    let store = Store::connect_with_clock(
        &with_database(&admin, &name),
        &crate::DbSettings::default(),
        clock,
    )
    .await
    .expect("connecting to the test database");
    Some(store)
}

/// The name of the template with every migration applied, building it if no
/// process has yet. It is built under another name and renamed when done,
/// so a template that exists is complete.
async fn template(conn: &mut PgConnection, admin: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut h = DefaultHasher::new();
    for m in crate::MIGRATOR.migrations.iter() {
        m.version.hash(&mut h);
        m.checksum.hash(&mut h);
    }
    let name = format!("{TEMPLATE_PREFIX}{:016x}", h.finish());
    if template_exists(conn, &name).await {
        return name;
    }
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(TEMPLATE_LOCK)
        .execute(&mut *conn)
        .await
        .expect("locking the test template");
    if !template_exists(conn, &name).await {
        let building = format!("{name}_new");
        exec(
            conn,
            format!("DROP DATABASE IF EXISTS {building} WITH (FORCE)"),
        )
        .await;
        exec(conn, format!("CREATE DATABASE {building}")).await;
        let store = Store::connect(&with_database(admin, &building))
            .await
            .expect("connecting to the test template");
        store.migrate().await.expect("migrating the test template");
        // A template can't be copied while anyone is connected to it.
        store.pool().close().await;
        exec(conn, format!("ALTER DATABASE {building} RENAME TO {name}")).await;
        let made = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        exec(conn, format!("COMMENT ON DATABASE {name} IS '{made}'")).await;
    }
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(TEMPLATE_LOCK)
        .execute(&mut *conn)
        .await
        .expect("unlocking the test template");
    name
}

/// Runs SQL built from names that are ours.
async fn exec(conn: &mut PgConnection, sql: String) {
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .expect("building the test template");
}

async fn template_exists(conn: &mut PgConnection, name: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(&mut *conn)
        .await
        .expect("looking for the test template")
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

/// The admin URL, or `None` (with a note on stderr) when there is no
/// Postgres and `KILN_REQUIRE_DB` isn't set.
fn admin_or_skip() -> Option<String> {
    let Some(admin) = admin_url() else {
        if std::env::var_os("KILN_REQUIRE_DB").is_some_and(|v| !v.is_empty()) {
            panic!("KILN_REQUIRE_DB is set, but there is no Postgres for tests");
        }
        eprintln!("skipping: no Postgres (set KILN_TEST_DATABASE_URL or start Docker)");
        return None;
    };
    Some(admin)
}

/// Prunes old databases, once per process, unless another process is
/// pruning right now.
async fn prune_once(conn: &mut PgConnection) {
    PRUNED
        .get_or_init(|| async move {
            let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                .bind(PRUNE_LOCK)
                .fetch_one(&mut *conn)
                .await
                .unwrap_or(false);
            if locked {
                prune(conn, SystemTime::now() - PRUNE_AFTER).await;
                let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
                    .bind(PRUNE_LOCK)
                    .execute(&mut *conn)
                    .await;
            }
        })
        .await;
}

async fn empty_database() -> Option<Store> {
    let admin = admin_or_skip()?;
    let mut conn = connect_retrying(&admin).await;
    prune_once(&mut conn).await;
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
    let mut dropped = prune_templates(conn, before).await;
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

/// Drops templates made before `before` (by the time in their comment)
/// other than the newest: those are for migrations from older commits. A
/// test still copying one waits for its lock and then fails, which can only
/// happen to a run older than [`PRUNE_AFTER`] of another branch.
async fn prune_templates(conn: &mut PgConnection, before: Duration) -> usize {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT datname::text, shobj_description(oid, 'pg_database') FROM pg_database
         WHERE starts_with(datname, $1) ORDER BY 2 DESC NULLS LAST",
    )
    .bind(TEMPLATE_PREFIX)
    .fetch_all(&mut *conn)
    .await
    .unwrap_or_default();
    let mut dropped = 0;
    for (name, made) in rows.into_iter().skip(1) {
        let made = made.and_then(|m| m.parse::<u64>().ok()).unwrap_or(0);
        if Duration::from_secs(made) >= before || name.ends_with("_new") {
            continue;
        }
        let sql = format!("DROP DATABASE IF EXISTS {name}");
        if sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *conn)
            .await
            .is_ok()
        {
            dropped += 1;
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
    // One test process at a time looks at the container and starts or
    // replaces it: without the lock, a process can look between another's
    // `docker rm` and `docker run`.
    let lock = std::fs::File::create(std::env::temp_dir().join("kiln-test-postgres.lock")).ok()?;
    lock.lock().ok()?;
    let config = docker(&[
        "inspect",
        "--format",
        r#"{{index .Config.Labels "dev.kiln.test.config"}}"#,
        CONTAINER,
    ]);
    if config.as_deref().is_some_and(|c| c != CONFIG) {
        // Made by older code, with other settings: replace it. Its
        // databases are all throwaway.
        let _ = docker(&["rm", "--force", "--volumes", CONTAINER]);
    }
    let running = docker(&["inspect", "--format", "{{.State.Running}}", CONTAINER]);
    match running.as_deref() {
        Some("true") => {}
        Some(_) => {
            let _ = docker(&["start", CONTAINER]);
        }
        None => {
            // Another test process may start it at the same moment; then
            // this fails on the name and the container exists anyway.
            let password = format!("POSTGRES_PASSWORD={PASSWORD}");
            let pgport = format!("PGPORT={HOST_PORT}");
            let label = format!("dev.kiln.test.config={CONFIG}");
            let mut args = vec![
                "run",
                "--detach",
                "--name",
                CONTAINER,
                "--label",
                "dev.kiln.test=true",
                "--label",
                &label,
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
            // Throwaway data: nothing needs to reach the disk. Every test
            // process has a pool of up to 16 connections.
            args.extend([
                "-c",
                "fsync=off",
                "-c",
                "synchronous_commit=off",
                "-c",
                "full_page_writes=off",
                "-c",
                "max_connections=500",
            ]);
            let _ = docker(&args);
        }
    }
    drop(lock);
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
    // Connect the way the container was made, not the way this process
    // would make it: runs with and without KILN_DOCKER_NETWORK=host share
    // the one container, whichever made it.
    let mode = docker(&[
        "inspect",
        "--format",
        "{{.HostConfig.NetworkMode}}",
        CONTAINER,
    ])?;
    if mode == "host" {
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
