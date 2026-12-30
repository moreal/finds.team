use std::time::Instant;

use sqlx::{Connection, PgConnection, Row};

struct Migration {
    version: i32,
    script: &'static str,
    sql: &'static str,
}

macro_rules! migrations {
    ($($version:literal => $script:literal),* $(,)?) => {
        &[$(Migration {
            version: $version,
            script: $script,
            sql: include_str!(concat!("../migrations/", $script)),
        }),*]
    };
}

const MIGRATIONS: &[Migration] = migrations![
    1 => "V1__initial_schema.sql",
    2 => "V2__mail_outbox.sql",
    3 => "V3__command_audit.sql",
    4 => "V4__mail_correlation.sql",
    5 => "V5__identity.sql",
    6 => "V6__auth_rate_buckets.sql",
    7 => "V7__pending_crawl_maintenance_index.sql",
    8 => "V8__posting_enrichment.sql",
    9 => "V9__passkey_management_identity.sql",
];

/// Any constant shared by every instance serves; it only has to differ from other lock users.
const MIGRATION_LOCK: i64 = 0x6669_6e64_732e_6d67;

#[derive(Debug)]
pub enum MigrationError {
    Database(sqlx::Error),
    /// The history and the bundled migrations disagree, so nothing was changed.
    History(String),
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(error) => write!(f, "Database migration failed: {error}"),
            Self::History(message) => write!(f, "Database migration refused: {message}"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<sqlx::Error> for MigrationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Applies pending migrations and records them in Flyway's `flyway_schema_history`, so databases
/// created by either tool stay compatible with both.
pub async fn migrate(connection: &mut PgConnection) -> Result<usize, MigrationError> {
    migrate_to(connection, i32::MAX).await
}

/// [`migrate`], but only up to a schema version.
pub async fn migrate_to(connection: &mut PgConnection, target: i32) -> Result<usize, MigrationError> {
    sqlx::query("SELECT pg_advisory_lock($1)").bind(MIGRATION_LOCK).execute(&mut *connection).await?;
    let result = apply_pending(connection, target).await;
    sqlx::query("SELECT pg_advisory_unlock($1)").bind(MIGRATION_LOCK).execute(&mut *connection).await?;
    result
}

async fn apply_pending(connection: &mut PgConnection, target: i32) -> Result<usize, MigrationError> {
    // Flyway's own definition of the table.
    sqlx::raw_sql(
        r#"CREATE TABLE IF NOT EXISTS flyway_schema_history (
             installed_rank INT NOT NULL CONSTRAINT flyway_schema_history_pk PRIMARY KEY,
             version VARCHAR(50),
             description VARCHAR(200) NOT NULL,
             type VARCHAR(20) NOT NULL,
             script VARCHAR(1000) NOT NULL,
             checksum INTEGER,
             installed_by VARCHAR(100) NOT NULL,
             installed_on TIMESTAMP NOT NULL DEFAULT now(),
             execution_time INTEGER NOT NULL,
             success BOOLEAN NOT NULL
           );
           CREATE INDEX IF NOT EXISTS flyway_schema_history_s_idx ON flyway_schema_history (success)"#,
    )
    .execute(&mut *connection)
    .await?;
    let applied = applied_version(connection).await?;
    let pending = MIGRATIONS.iter().filter(|migration| migration.version > applied && migration.version <= target);
    let mut count = 0;
    for migration in pending {
        apply(connection, migration).await?;
        tracing::info!(script = migration.script, "Applied database migration");
        count += 1;
    }
    Ok(count)
}

/// The highest applied version, after checking that every applied migration is the bundled one.
async fn applied_version(connection: &mut PgConnection) -> Result<i32, MigrationError> {
    let rows = sqlx::query(
        "SELECT version, type, checksum, success FROM flyway_schema_history
         WHERE version IS NOT NULL ORDER BY installed_rank",
    )
    .fetch_all(connection)
    .await?;
    let refuse = |message: String| Err(MigrationError::History(message));
    let latest = MIGRATIONS.last().map_or(0, |migration| migration.version);
    let mut highest = 0;
    let mut applied = Vec::new();
    for row in rows {
        let text: String = row.try_get("version")?;
        let Ok(version) = text.parse::<i32>() else { return refuse(format!("unknown version {text}")) };
        if !row.try_get::<bool, _>("success")? {
            return refuse(format!("version {version} previously failed and needs repair"));
        }
        highest = highest.max(version);
        if row.try_get::<&str, _>("type")? == "BASELINE" {
            applied.extend(1..=version);
            continue;
        }
        applied.push(version);
        match MIGRATIONS.iter().find(|migration| migration.version == version) {
            Some(migration) if row.try_get::<Option<i32>, _>("checksum")? != Some(checksum(migration.sql)) => {
                return refuse(format!("version {version} was applied with different content"));
            }
            None if version <= latest => return refuse(format!("applied version {version} is not bundled")),
            _ => {}
        }
    }
    match MIGRATIONS.iter().find(|migration| migration.version < highest && !applied.contains(&migration.version)) {
        Some(skipped) => refuse(format!("version {} was skipped", skipped.version)),
        None => Ok(highest),
    }
}

async fn apply(connection: &mut PgConnection, migration: &Migration) -> Result<(), MigrationError> {
    let started = Instant::now();
    let mut transaction = connection.begin().await?;
    sqlx::raw_sql(migration.sql).execute(&mut *transaction).await?;
    let description = migration.script.split_once("__").map_or("", |(_, rest)| rest).trim_end_matches(".sql");
    sqlx::query(
        "INSERT INTO flyway_schema_history
           (installed_rank, version, description, type, script, checksum, installed_by, execution_time, success)
         SELECT coalesce(max(installed_rank), 0) + 1, $1, $2, 'SQL', $3, $4, current_user, $5, true
         FROM flyway_schema_history",
    )
    .bind(migration.version.to_string())
    .bind(description.replace('_', " "))
    .bind(migration.script)
    .bind(checksum(migration.sql))
    .bind(i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX))
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Flyway's checksum: CRC-32 of the text without line terminators.
fn checksum(sql: &str) -> i32 {
    let mut crc = crc32fast::Hasher::new();
    for line in sql.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        crc.update(line.as_bytes());
    }
    crc.finalize().cast_signed()
}
