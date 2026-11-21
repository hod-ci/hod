//! The server's state in Postgres (ADR-0008, docs/design/server-state.md):
//! the migrations and every query. Org data is only reachable through an
//! [`OrgId`], which only this crate creates, so a query without an org
//! doesn't compile (ADR-0011).

use std::fmt;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

pub mod forges;
pub mod runners;
pub mod runs;
pub mod testing;

pub use forges::{ClaimedDelivery, Delivery, DeliveryStatus, NewDelivery, NewStatus, StoredStatus};
pub use runners::{NewRunner, Runner};
pub use runs::{Ending, Job, LockedRun, NewJob, NewRun, Project, Run, RunTx};

/// The schema's migrations, applied by [`Store::migrate`].
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// An org the store has seen. Every function that reads or writes org data
/// takes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrgId(Uuid);

impl OrgId {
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

/// A store error.
#[derive(Debug)]
pub enum Error {
    /// A query or the connection failed.
    Db(sqlx::Error),
    /// Applying migrations failed.
    Migrate(sqlx::migrate::MigrateError),
    /// Generating a random secret failed.
    Random(getrandom::Error),
    /// A row holds a value the code doesn't know, such as a status.
    Corrupt(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Db(e) => write!(f, "database: {e}"),
            Error::Migrate(e) => write!(f, "migrations: {e}"),
            Error::Random(e) => write!(f, "random: {e}"),
            Error::Corrupt(e) => write!(f, "database: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Error::Db(e)
    }
}

/// A result from the store.
pub type Result<T> = std::result::Result<T, Error>;

/// A status, result or reason code from a row.
pub(crate) fn parse<T: std::str::FromStr<Err = String>>(s: &str) -> Result<T> {
    s.parse().map_err(Error::Corrupt)
}

/// An optional status, result or reason code from a row.
pub(crate) fn parse_opt<T: std::str::FromStr<Err = String>>(s: Option<&str>) -> Result<Option<T>> {
    s.map(parse).transpose()
}

/// The server's database.
#[derive(Debug, Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    /// Connects to `url` (a `postgres://` URL).
    pub async fn connect(url: &str) -> Result<Store> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .acquire_timeout(Duration::from_secs(10))
            .connect(url)
            .await?;
        Ok(Store { pool })
    }

    /// The connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Applies pending migrations. Safe when several servers start at once:
    /// the migrator holds an advisory lock while it runs.
    pub async fn migrate(&self) -> Result<()> {
        MIGRATOR.run(&self.pool).await.map_err(Error::Migrate)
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
