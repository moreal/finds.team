//! PostgreSQL implementations of the application's ports.

mod accounts;
mod crawl;
mod crypto;
mod discovery;
mod identity;
mod migrations;
mod operations;
mod outbox;
mod pages;
mod postings;
mod security;
mod timestamp;
mod transaction;

use std::sync::Arc;

use finds_application::Error;
use finds_application::ports::MailPayloadCrypto;
use finds_domain::Invalid;
use sqlx::PgPool;

pub use crypto::AesGcmMailPayloadCrypto;
pub use migrations::{MigrationError, migrate, migrate_to};
pub use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// Implements every persistence port over one connection pool.
#[derive(Clone)]
pub struct Postgres {
    pool: PgPool,
    mail_crypto: Arc<dyn MailPayloadCrypto>,
}

impl Postgres {
    pub fn new(pool: PgPool, mail_crypto: Arc<dyn MailPayloadCrypto>) -> Self {
        Self { pool, mail_crypto }
    }

    pub async fn is_available(&self) -> bool {
        sqlx::query("SELECT 1").execute(&self.pool).await.is_ok()
    }
}

/// A failure inside this adapter, before it is reduced to what may leave it.
#[derive(Debug)]
enum StoreError {
    Sql(sqlx::Error),
    Application(Error),
}

type Stored<T> = Result<T, StoreError>;

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sql(error)
    }
}

impl From<Error> for StoreError {
    fn from(error: Error) -> Self {
        Self::Application(error)
    }
}

impl From<Invalid> for StoreError {
    fn from(error: Invalid) -> Self {
        Self::Application(error.into())
    }
}

impl From<StoreError> for Error {
    /// Server diagnostics can quote bound values, so only the SQLSTATE is kept.
    fn from(error: StoreError) -> Self {
        let sql = match error {
            StoreError::Application(error) => return error,
            StoreError::Sql(error) => error,
        };
        Self::Infrastructure(match &sql {
            sqlx::Error::Database(error) => {
                format!("Persistence failed ({})", error.code().as_deref().unwrap_or("unknown"))
            }
            sqlx::Error::Io(error) => format!("Persistence failed ({})", error.kind()),
            sqlx::Error::PoolTimedOut => "Persistence failed (no connection available)".into(),
            sqlx::Error::ColumnDecode { index, .. } => format!("Persistence failed (unreadable column {index})"),
            _ => "Persistence failed".into(),
        })
    }
}

fn ensure(condition: bool, message: &'static str) -> Stored<()> {
    if condition { Ok(()) } else { Err(Error::Invariant(message).into()) }
}

fn stored<T>(value: Option<T>, message: &'static str) -> Stored<T> {
    value.ok_or_else(|| Error::Invariant(message).into())
}

fn batch_limit(limit: u32) -> Stored<i64> {
    ensure((1..=1000).contains(&limit), "Invalid maintenance limit")?;
    Ok(limit.into())
}
