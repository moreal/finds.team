#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use adapter_persistence::{AesGcmMailPayloadCrypto, PgConnectOptions, PgPoolOptions, Postgres, migrate_to};
use finds_application::command::{CommandMetadata, TraceIds};
use finds_application::ports::*;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId, UserRole, UserStatus};
use finds_domain::time::Instant;
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const USER: UserId = UserId(Uuid::from_u128(1));
pub const EMAIL: &str = "Private@Example.test";
pub const KEY: u8 = 9;

/// A database of its own for each test, owned by the administrator of the test server.
pub struct Database {
    pub options: PgConnectOptions,
    /// Connected as the owner of the schema.
    pub owner: PgPool,
    /// Adapters connected as the runtime role, as in production.
    pub store: Postgres,
    pub runtime: PgPool,
}

fn server() -> PgConnectOptions {
    std::env::var("FINDS_TEST_DATABASE_URL")
        .expect("Set FINDS_TEST_DATABASE_URL to a PostgreSQL superuser URL, such as postgres://postgres:…@localhost")
        .parse()
        .expect("FINDS_TEST_DATABASE_URL must be a PostgreSQL URL")
}

async fn drop_databases_of_earlier_runs(admin: &mut PgConnection, before: i64) {
    let old: Vec<String> = sqlx::query_scalar(
        "SELECT datname FROM pg_database
         WHERE datname ~ '^finds_test_[0-9]+_' AND split_part(datname, '_', 3)::bigint < $1",
    )
    .bind(before)
    .fetch_all(&mut *admin)
    .await
    .unwrap();
    for name in old {
        admin.execute(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).await.unwrap();
    }
}

impl Database {
    pub async fn new() -> Self {
        Self::at_version(i32::MAX).await
    }

    pub async fn at_version(version: i32) -> Self {
        let server = server();
        let started = Instant::now().epoch_seconds();
        let name = format!("finds_test_{started}_{}", Uuid::new_v4().simple());
        let mut admin = PgConnection::connect_with(&server).await.unwrap();
        admin
            .execute(
                "SELECT pg_advisory_lock(1);
                 DO $$ BEGIN
                   IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'finds_app') THEN CREATE ROLE finds_app; END IF;
                 END $$;
                 SELECT pg_advisory_unlock(1)",
            )
            .await
            .unwrap();
        drop_databases_of_earlier_runs(&mut admin, started - 3600).await;
        admin.execute(AssertSqlSafe(format!("CREATE DATABASE {name}"))).await.unwrap();
        let options = server.database(&name);
        migrate_to(&mut PgConnection::connect_with(&options).await.unwrap(), version).await.unwrap();
        let owner = PgPoolOptions::new().max_connections(2).connect_lazy_with(options.clone());
        let runtime = PgPoolOptions::new()
            .max_connections(12)
            .connect_lazy_with(options.clone().options([("role", "finds_app")]));
        Self { store: Postgres::new(runtime.clone(), Arc::new(crypto())), options, owner, runtime }
    }

    pub async fn execute(&self, sql: impl Into<String>) {
        self.owner.execute(AssertSqlSafe(sql.into())).await.unwrap();
    }

    pub async fn rejects(&self, sql: impl Into<String>) -> String {
        code(self.owner.execute(AssertSqlSafe(sql.into())).await)
    }

    pub async fn runtime_rejects(&self, sql: &'static str) -> String {
        code(self.runtime.execute(sql).await)
    }

    pub async fn row(&self, sql: impl Into<String>) -> PgRow {
        self.owner.fetch_one(AssertSqlSafe(sql.into())).await.unwrap()
    }

    pub async fn count(&self, table: &str) -> i64 {
        self.scalar(format!("SELECT count(*) FROM {table}")).await
    }

    pub async fn counts<const N: usize>(&self, tables: [&str; N]) -> [i64; N] {
        let mut counts = [0; N];
        for (count, table) in counts.iter_mut().zip(tables) {
            *count = self.count(table).await;
        }
        counts
    }

    pub async fn text(&self, sql: impl Into<String>) -> Option<String> {
        self.scalar(sql).await
    }

    pub async fn scalar<T>(&self, sql: impl Into<String>) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(AssertSqlSafe(sql.into())).fetch_one(&self.owner).await.unwrap()
    }

    pub async fn begin(&self) -> Box<dyn Transaction> {
        self.store.begin().await.unwrap()
    }

    pub async fn site(&self, host: &str, name: &str) -> CareerSite {
        let mut tx = self.begin().await;
        let SiteInsertion::Inserted(site) = tx.insert_site(&new_site(host, name)).await.unwrap() else {
            panic!("{host} exists")
        };
        tx.commit().await.unwrap();
        site
    }

    /// An active administrator with one Passkey per given ID and one session.
    pub async fn account(&self, credentials: &[&str]) -> UserSession {
        let mut tx = self.begin().await;
        let email = EmailAddress::new(EMAIL).unwrap();
        tx.lock_user(&email).await.unwrap();
        tx.save_user(&User::pending(USER, email.clone())).await.unwrap();
        for id in credentials {
            assert!(tx.insert_credential(&passkey(USER, id)).await.unwrap());
        }
        let ids = credentials.iter().map(|id| CredentialId::new(*id).unwrap());
        let roles = [UserRole::User, UserRole::Admin];
        tx.save_user(&User::restore(USER, email, UserStatus::Active, roles, ids).unwrap()).await.unwrap();
        let session = session(Uuid::new_v4());
        tx.save_session(&session).await.unwrap();
        tx.commit().await.unwrap();
        session
    }
}

fn code<T>(result: Result<T, sqlx::Error>) -> String {
    match result {
        Err(sqlx::Error::Database(error)) => error.code().unwrap().into_owned(),
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("the statement was accepted"),
    }
}

pub fn crypto() -> AesGcmMailPayloadCrypto {
    AesGcmMailPayloadCrypto::new(1, [(1, Zeroizing::new([KEY; 32]))].into()).unwrap()
}

pub fn now() -> Instant {
    "2026-09-23T00:00:00Z".parse().unwrap()
}

pub fn after(seconds: u64) -> Instant {
    now().saturating_add(Duration::from_secs(seconds))
}

pub fn ago(seconds: u64) -> Instant {
    now().saturating_sub(Duration::from_secs(seconds))
}

pub fn metadata() -> CommandMetadata {
    CommandMetadata { trace: TraceIds::random(), idempotency_key: Uuid::new_v4() }
}

pub fn new_site(host: &str, name: &str) -> NewCareerSite {
    NewCareerSite {
        canonical_base_url: SiteUrl::parse(&format!("https://{host}")).unwrap(),
        provider: SourceProvider::Ninehire,
        display_name: name.into(),
        crawl_settings: CrawlSettings::default(),
    }
}

pub fn site_id(id: i64) -> CareerSiteId {
    CareerSiteId::new(id).unwrap()
}

pub fn passkey(user_id: UserId, id: &str) -> PasskeyCredential {
    let transports = ["internal".to_owned(), "usb".to_owned()].into();
    PasskeyCredential {
        user_id,
        material: PasskeyMaterial::new(CredentialId::new(id).unwrap(), vec![1, 2, 3], 7, transports, true, false)
            .unwrap(),
        created_at: now(),
        label: "Passkey".into(),
        last_used_at: None,
    }
}

pub fn session(id: Uuid) -> UserSession {
    UserSession {
        id: UserSessionId(id),
        user_id: USER,
        created_at: now(),
        expires_at: after(3600),
        authenticated_at: now(),
        revoked_at: None,
    }
}
