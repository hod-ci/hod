//! The server's state in Postgres (ADR-0008, design/server-state.md):
//! the migrations and every query. Org data is only reachable through an
//! [`OrgId`], which only this crate creates, so a query without an org
//! doesn't compile (ADR-0011).

use std::fmt;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

pub mod audit;
pub mod cache;
pub mod clock;
pub mod components;
pub mod concurrency;
pub mod forges;
pub mod guards;
pub mod invites;
pub mod logs;
pub mod oidc;
pub mod rows;
pub mod runners;
pub mod runs;
pub mod schedules;
pub mod secrets;
pub mod sessions;
pub mod signin;
#[cfg(feature = "testing")]
pub mod testing;
pub mod tokens;
pub mod users;

pub use audit::{AuditActor, AuditEvent, AuditFilter, NewAuditEvent};
pub use cache::{CacheContext, CacheEntry, NewCacheEntry};
pub use clock::Clock;
pub use forges::{ClaimedDelivery, Delivery, DeliveryStatus, NewDelivery, NewStatus, StoredStatus};
pub use hod_auth::UserId;
pub use invites::{Accepted, Invite, NewInvite};
pub use runners::{
    AssertionId, ConfiguredToken, JobToken, NewRunner, RegistrationToken, Runner, RunnerInfo,
    RunnerKey, RunnerRow, RunnerTrust,
};
pub use runs::{
    Ending, HistoryRun, Job, LockedRun, NewJob, NewRun, Project, RepoIdentity, Run, RunFilter,
    RunState, RunTx, TextQuery, Visible, branch_glob,
};
pub use sessions::{LiveSession, SessionOwner};
pub use signin::{LoginAttempt, OrgRule, SignedInIdentity};
pub use users::{Identity, OrgMember, ProjectMember, User};

/// The schema's migrations, applied by [`Store::migrate`].
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// An org the store has seen. Every function that reads or writes org data
/// takes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrgId(Uuid);

impl OrgId {
    /// An org ID no store has seen, for tests that need one without a
    /// database.
    #[cfg(feature = "testing")]
    pub fn for_tests(id: Uuid) -> OrgId {
        OrgId(id)
    }

    /// The org's ID.
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for OrgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A store error. The database's own error is its `source()`: print it
/// with `hod_api::Chain`, as `database: <cause>`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A query or the connection failed.
    #[error("database")]
    Db(#[from] sqlx::Error),
    /// Applying migrations failed.
    #[error("migrations")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// Generating a random secret failed.
    #[error("random: {0}")]
    Random(getrandom::Error),
    /// A row holds a value the code doesn't know, such as a status.
    #[error("database: {0}")]
    Corrupt(String),
    /// The database is a Postgres older than [`MIN_POSTGRES`].
    #[error(
        "the database is Postgres {0}; Hod needs Postgres {major} or newer",
        major = MIN_POSTGRES / 10000
    )]
    OldPostgres(String),
    /// The change would leave an org without an owner.
    #[error("an org needs an owner: this is its last one")]
    LastOwner,
    /// A project role for someone who isn't a member of the org.
    #[error("the user isn't a member of the org")]
    NotMember,
    /// A membership for a user that doesn't exist.
    #[error("no such user")]
    NoSuchUser,
    /// A configured registration token is already stored for another org,
    /// pool or trust, as a token made through the API.
    #[error("{0}")]
    TokenConflict(String),
    /// A repository URL with no repository key (`hod_api::repo_key`).
    #[error("{0:?} is not a repository URL")]
    NotRepoUrl(String),
    /// A forge repository's name is held by a project that isn't on the
    /// forge: which of the two the repository is, is the operator's call.
    #[error("{0}")]
    RepoConflict(String),
}

/// The key projects and pushes are found by: one for every URL that names
/// the same repository.
pub(crate) fn repo_key(repo_url: &str) -> Result<String> {
    hod_api::repo_key(repo_url).ok_or_else(|| Error::NotRepoUrl(repo_url.to_string()))
}

/// A count, size, offset or sequence number as a Postgres `bigint`. Past
/// `i64::MAX`, which none reaches, it saturates rather than wrapping to a
/// negative number.
pub(crate) fn to_db(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// A count, size, offset or sequence number from a `bigint` column. Those
/// are never negative; a negative one reads as 0.
pub(crate) fn from_db(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// A result from the store.
pub type Result<T> = std::result::Result<T, Error>;

/// A status, result or reason code from a row.
pub(crate) fn parse<T: std::str::FromStr<Err = String>>(s: &str) -> Result<T> {
    s.parse().map_err(Error::Corrupt)
}

/// A role from a row.
pub(crate) fn parse_role<T: std::str::FromStr<Err = hod_auth::UnknownRole>>(s: &str) -> Result<T> {
    s.parse()
        .map_err(|e: hod_auth::UnknownRole| Error::Corrupt(e.to_string()))
}

/// An optional status, result or reason code from a row.
pub(crate) fn parse_opt<T: std::str::FromStr<Err = String>>(s: Option<&str>) -> Result<Option<T>> {
    s.map(parse).transpose()
}

/// Wakes `channel`'s listeners for `org` (the payload is the org ID),
/// once `e`'s transaction (if any) ends well: Postgres delivers `NOTIFY`
/// at commit and drops it on rollback.
pub(crate) async fn notify_org<'e>(
    e: impl sqlx::PgExecutor<'e>,
    channel: &str,
    org: OrgId,
) -> Result<()> {
    sqlx::query!("SELECT pg_notify($1, $2)", channel, org.0.to_string())
        .execute(e)
        .await?;
    Ok(())
}

/// The oldest Postgres the schema works with (`server_version_num`): it
/// uses `uuidv7()` and `RETURNING old.*`, which came in Postgres 18.
pub const MIN_POSTGRES: i32 = 18_00_00;

/// How long a statement of a sweep across every org may run
/// ([`Store::maintenance`]).
pub const MAINTENANCE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How the server uses the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbSettings {
    /// The most connections in the pool. Each lock a background loop holds
    /// ([`AdvisoryLock`]) and each listener takes one more.
    pub max_connections: u32,
    /// The longest a statement may run before Postgres cancels it.
    pub statement_timeout: Duration,
    /// The longest a statement may wait for a lock before it fails.
    pub lock_timeout: Duration,
}

impl Default for DbSettings {
    fn default() -> Self {
        DbSettings {
            max_connections: 16,
            statement_timeout: Duration::from_secs(30),
            lock_timeout: Duration::from_secs(10),
        }
    }
}

/// Sets a test clock's offset on a connection (see [`Clock`]).
async fn set_offset(
    conn: &mut sqlx::PgConnection,
    offset: Option<String>,
) -> std::result::Result<(), sqlx::Error> {
    if let Some(offset) = offset {
        sqlx::query("SELECT set_config('hod.now_offset', $1, false)")
            .bind(offset)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// The server's database.
#[derive(Debug, Clone)]
pub struct Store {
    pool: PgPool,
    clock: Clock,
}

impl Store {
    /// Connects to `url` (a `postgres://` URL) with the default settings.
    pub async fn connect(url: &str) -> Result<Store> {
        Store::connect_with(url, &DbSettings::default()).await
    }

    /// Connects to `url` (a `postgres://` URL). Every connection is named
    /// `hod-server` (in `pg_stat_activity`) and has the timeouts in
    /// `settings`, and none may stay idle in a transaction for more than a
    /// minute: no code path holds one open that long. Refuses a Postgres
    /// older than [`MIN_POSTGRES`].
    pub async fn connect_with(url: &str, settings: &DbSettings) -> Result<Store> {
        Store::connect_with_clock(url, settings, Clock::system()).await
    }

    /// As [`Store::connect_with`], with the time read from `clock`. A test
    /// clock's offset is set (`hod.now_offset`, read by `hod_now()`) on
    /// every connection the pool hands out, so queries see its jumps.
    pub async fn connect_with_clock(
        url: &str,
        settings: &DbSettings,
        clock: Clock,
    ) -> Result<Store> {
        let ms = |d: Duration| d.as_millis().to_string();
        let options = url
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name("hod-server")
            .options([
                ("statement_timeout", ms(settings.statement_timeout)),
                ("lock_timeout", ms(settings.lock_timeout)),
                ("idle_in_transaction_session_timeout", "60000".to_string()),
            ]);
        let mut pool = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(Duration::from_secs(10));
        if clock.is_test() {
            let c = clock.clone();
            pool = pool.after_connect(move |conn, _| {
                let offset = c.pg_offset();
                Box::pin(async move { set_offset(conn, offset).await })
            });
            let c = clock.clone();
            pool = pool.before_acquire(move |conn, _| {
                let offset = c.pg_offset();
                Box::pin(async move { set_offset(conn, offset).await.map(|()| true) })
            });
        }
        let pool = pool.connect_with(options).await?;
        let version: i32 =
            sqlx::query_scalar!(r#"SELECT current_setting('server_version_num')::int AS "v!""#)
                .fetch_one(&pool)
                .await?;
        if version < MIN_POSTGRES {
            let name: String =
                sqlx::query_scalar!(r#"SELECT current_setting('server_version') AS "v!""#)
                    .fetch_one(&pool)
                    .await?;
            return Err(Error::OldPostgres(name));
        }
        Ok(Store { pool, clock })
    }

    /// The clock queries read the time from.
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// The connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A transaction for a sweep across every org (expiry, pruning), which
    /// may take longer than the pool's `statement_timeout` on a big install:
    /// its statements get up to [`MAINTENANCE_TIMEOUT`].
    pub(crate) async fn maintenance(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SET LOCAL statement_timeout = {}",
            MAINTENANCE_TIMEOUT.as_millis()
        )))
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }

    /// Applies pending migrations. Safe when several servers start at once:
    /// the migrator holds an advisory lock while it runs. They run on a
    /// connection of their own, without the pool's timeouts: a migration
    /// may take long, and the servers waiting for the migrator's lock must
    /// wait. A migration sets its own `lock_timeout` (CONTRIBUTING.md).
    pub async fn migrate(&self) -> Result<()> {
        let mut conn = self.pool.acquire().await?.detach();
        sqlx::query!("SET statement_timeout = 0")
            .execute(&mut conn)
            .await?;
        sqlx::query!("SET lock_timeout = 0")
            .execute(&mut conn)
            .await?;
        MIGRATOR.run(&mut conn).await.map_err(Error::Migrate)?;
        sqlx::Connection::close(conn).await?;
        Ok(())
    }

    /// Checks that the database answers.
    pub async fn ping(&self) -> Result<()> {
        sqlx::query!("SELECT 1 AS one")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// The org named `name`, created if it doesn't exist yet.
    pub async fn ensure_org(&self, name: &str) -> Result<OrgId> {
        sqlx::query!(
            "INSERT INTO orgs (id, name) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING",
            Uuid::now_v7(),
            name
        )
        .execute(&self.pool)
        .await?;
        let id = sqlx::query_scalar!("SELECT id FROM orgs WHERE name = $1", name)
            .fetch_one(&self.pool)
            .await?;
        Ok(OrgId(id))
    }

    /// The org named `name`, if it exists.
    pub async fn org(&self, name: &str) -> Result<Option<OrgId>> {
        let id = sqlx::query_scalar!("SELECT id FROM orgs WHERE name = $1", name)
            .fetch_optional(&self.pool)
            .await?;
        Ok(id.map(OrgId))
    }

    /// The server-wide 32-byte secret named `name`, generated on first use.
    /// Every server sharing the database gets the same one.
    pub async fn server_key(&self, name: &str) -> Result<Vec<u8>> {
        let mut secret = vec![0u8; 32];
        getrandom::fill(&mut secret).map_err(Error::Random)?;
        sqlx::query!(
            "INSERT INTO server_keys (name, secret) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING",
            name,
            secret
        )
        .execute(&self.pool)
        .await?;
        let secret = sqlx::query_scalar!("SELECT secret FROM server_keys WHERE name = $1", name)
            .fetch_one(&self.pool)
            .await?;
        Ok(secret)
    }
}

/// An advisory lock, held by a session on a connection of its own, outside
/// the pool, until [`AdvisoryLock::release`]d or dropped. No transaction
/// stays open while it is held, so the work it guards can take long (git
/// fetches, blob storage). Dropping it closes the connection, and Postgres
/// releases the lock with it, as it does when a server dies.
pub struct AdvisoryLock(sqlx::PgConnection);

impl AdvisoryLock {
    /// Releases the lock and closes its connection.
    pub async fn release(mut self) -> Result<()> {
        sqlx::query!("SELECT pg_advisory_unlock_all()")
            .execute(&mut self.0)
            .await?;
        sqlx::Connection::close(self.0).await?;
        Ok(())
    }
}

/// One announcement from a [`Listener`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// The channel, such as [`runners::JOBS_CHANNEL`].
    pub channel: String,
    /// The payload: the org's ID.
    pub payload: String,
}

/// `LISTEN` on some channels, over one connection.
pub struct Listener(sqlx::postgres::PgListener);

impl Listener {
    /// Waits for the next announcement. Reconnects by itself when the
    /// connection drops; announcements made meanwhile are lost, so a caller
    /// should treat an error as "anything may have happened".
    pub async fn recv(&mut self) -> Result<Notification> {
        let n = self.0.recv().await?;
        Ok(Notification {
            channel: n.channel().to_string(),
            payload: n.payload().to_string(),
        })
    }
}

impl Store {
    /// The advisory lock `key` (such as [`runners::LEASE_WATCHER_LOCK`]), or
    /// `None` if another server holds it.
    pub async fn try_advisory_lock(&self, key: i64) -> Result<Option<AdvisoryLock>> {
        let mut conn = self.pool.acquire().await?;
        let got = sqlx::query_scalar!(r#"SELECT pg_try_advisory_lock($1) AS "got!""#, key)
            .fetch_one(&mut *conn)
            .await?;
        // Held: the connection leaves the pool with it. Not held: it goes
        // back, holding nothing.
        Ok(got.then(|| AdvisoryLock(conn.detach())))
    }

    /// The advisory lock on `name` in the key space `space` (two-key
    /// advisory locks, apart from [`Store::try_advisory_lock`]'s), or `None`
    /// if another server holds it.
    pub async fn try_named_lock(&self, space: i32, name: &str) -> Result<Option<AdvisoryLock>> {
        let mut conn = self.pool.acquire().await?;
        let got = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_lock($1, hashtext($2)) AS "got!""#,
            space,
            name
        )
        .fetch_one(&mut *conn)
        .await?;
        Ok(got.then(|| AdvisoryLock(conn.detach())))
    }

    /// Listens on `channels`.
    pub async fn listener(&self, channels: &[&str]) -> Result<Listener> {
        let mut l = sqlx::postgres::PgListener::connect_with(&self.pool).await?;
        l.listen_all(channels.iter().copied()).await?;
        Ok(Listener(l))
    }
}
