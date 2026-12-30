use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use finds_application::actor::Actor;
use finds_application::audit::{AuditEvent, AuditOutcome};
use finds_application::command::*;
use finds_application::crawl::CrawlRunId;
use finds_application::ports::*;
use finds_application::{Error, Result};
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::crawl::CrawlHistory;
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId};
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::types::Json;
use uuid::Uuid;

use crate::timestamp::Timestamp;
use crate::{Postgres, StoreError, Stored, crawl, ensure, outbox, stored};

/// The statements of one unit of work, on its own connection.
pub(crate) struct Work {
    pub(crate) sql: sqlx::Transaction<'static, sqlx::Postgres>,
    /// Normalized addresses whose advisory lock this transaction holds.
    pub(crate) locked: HashSet<String>,
    reserved: HashSet<CommandRequestKey>,
    mail_crypto: Arc<dyn MailPayloadCrypto>,
}

struct PostgresTransaction {
    work: Work,
    /// Set while an operation runs, so a failed or cancelled one leaves the transaction unusable.
    interrupted: bool,
}

#[async_trait]
impl Transactions for Postgres {
    async fn begin(&self) -> Result<Box<dyn Transaction>> {
        let sql = self.pool.begin().await.map_err(StoreError::from)?;
        let work =
            Work { sql, locked: HashSet::new(), reserved: HashSet::new(), mail_crypto: self.mail_crypto.clone() };
        Ok(Box::new(PostgresTransaction { work, interrupted: false }))
    }
}

macro_rules! transaction {
    ($($name:ident($($argument:ident: $type:ty),*) -> $result:ty;)*) => {
        #[async_trait]
        impl Transaction for PostgresTransaction {
            async fn commit(self: Box<Self>) -> Result<()> {
                ensure(!self.interrupted, "Transaction has failed")?;
                ensure(self.work.reserved.is_empty(), "Uncompleted command reservation")?;
                Ok(self.work.sql.commit().await.map_err(StoreError::from)?)
            }

            $(async fn $name(&mut self, $($argument: $type),*) -> Result<$result> {
                ensure(!self.interrupted, "Transaction has failed")?;
                self.interrupted = true;
                let result = self.work.$name($($argument),*).await?;
                self.interrupted = false;
                Ok(result)
            })*
        }
    };
}

transaction! {
    reserve_command(request: &CommandRequest) -> CommandReservation;
    complete_command(key: &CommandRequestKey, result: &StoredCommandResult) -> ();
    append_audit(event: &AuditEvent) -> ();
    enqueue_mail(metadata: &MailPayloadMetadata, plaintext: &[u8], now: Instant) -> ();
    site(id: CareerSiteId) -> Option<CareerSite>;
    site_by_host(host: &SiteHost) -> Option<CareerSite>;
    insert_site(site: &NewCareerSite) -> SiteInsertion;
    latest_crawl_history(site_id: CareerSiteId) -> Option<CrawlHistory>;
    acquire_crawl_lease(site_id: CareerSiteId, owner: &str, now: Instant, ttl: Duration) -> bool;
    start_crawl(site_id: CareerSiteId, started_at: Instant) -> CrawlRunId;
    lock_user(email: &EmailAddress) -> Option<User>;
    user(id: UserId) -> Option<User>;
    user_handle(id: UserId) -> Option<Vec<u8>>;
    save_user(user: &User) -> ();
    otp_state(email: &EmailAddress, purpose: VerificationPurpose) -> Option<OtpAccountState>;
    save_otp_state(state: &OtpAccountState) -> ();
    credential(id: &CredentialId) -> Option<PasskeyCredential>;
    credentials(user_id: UserId) -> Vec<PasskeyCredential>;
    insert_credential(credential: &PasskeyCredential) -> bool;
    remove_credential(id: &CredentialId) -> ();
    rename_credential(id: &CredentialId, label: &str) -> ();
    record_credential_use(id: &CredentialId, usage: CredentialUse) -> bool;
    credential_management_id(user_id: UserId, id: &CredentialId) -> Option<Uuid>;
    restricted_session(id: RestrictedSessionId) -> Option<RestrictedSession>;
    save_restricted_session(session: &RestrictedSession) -> ();
    invalidate_restricted_sessions(user_id: UserId, scope: RestrictedSessionScope, now: Instant) -> ();
    purge_restricted_sessions(now: Instant, limit: u32) -> u64;
    recovery_code(user_id: UserId) -> Option<RecoveryCodeHash>;
    save_recovery_code(code: &RecoveryCodeHash) -> ();
    session(id: UserSessionId) -> Option<UserSession>;
    sessions(user_id: UserId) -> Vec<UserSession>;
    save_session(session: &UserSession) -> ();
    revoke_session(id: UserSessionId, now: Instant) -> ();
    revoke_sessions(user_id: UserId, now: Instant, except: Option<UserSessionId>) -> ();
    save_challenge(challenge: &WebauthnChallenge) -> ();
    consume_challenge(expected: &WebauthnChallenge, now: Instant) -> bool;
    purge_challenges(now: Instant, limit: u32) -> u64;
}

const RESERVATION_ATTEMPTS: usize = 3;

impl Work {
    async fn reserve_command(&mut self, request: &CommandRequest) -> Stored<CommandReservation> {
        let key = &request.key;
        ensure(!self.reserved.contains(key), "Command already reserved in this transaction")?;
        // Retention can delete the conflicting row between the two statements, in which case the
        // key has to be arbitrated again.
        for _ in 0..RESERVATION_ATTEMPTS {
            let inserted = sqlx::query(
                "INSERT INTO command_requests
                   (scope, operation, idempotency_key, request_hash, created_at, retention, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
            )
            .bind(key.scope())
            .bind(key.operation())
            .bind(key.idempotency_key())
            .bind(request.request_hash.as_str())
            .bind(Timestamp(request.created_at))
            .bind(request.retention.name())
            .bind(request.expires_at().map(Timestamp))
            .execute(&mut *self.sql)
            .await?
            .rows_affected();
            if inserted == 1 {
                self.reserved.insert(key.clone());
                return Ok(CommandReservation::Reserved);
            }
            let row = sqlx::query(
                "SELECT request_hash, result FROM command_requests
                 WHERE scope = $1 AND operation = $2 AND idempotency_key = $3 FOR UPDATE",
            )
            .bind(key.scope())
            .bind(key.operation())
            .bind(key.idempotency_key())
            .fetch_optional(&mut *self.sql)
            .await?;
            let Some(row) = row else { continue };
            if row.try_get::<&str, _>("request_hash")? != request.request_hash.as_str() {
                return Ok(CommandReservation::Conflict);
            }
            let result: Option<Json<Value>> = row.try_get("result")?;
            let result = stored(result, "Command reservation has no completed result")?;
            return Ok(CommandReservation::Replay(decode_result(&result).ok_or(Error::UnsupportedCommandResult)?));
        }
        Err(Error::Invariant("Command reservation changed repeatedly during retention cleanup").into())
    }

    async fn complete_command(&mut self, key: &CommandRequestKey, result: &StoredCommandResult) -> Stored<()> {
        ensure(self.reserved.contains(key), "Command was not reserved by this transaction")?;
        let updated = sqlx::query(
            "UPDATE command_requests SET result = $4, completed_at = greatest(created_at, now())
             WHERE scope = $1 AND operation = $2 AND idempotency_key = $3 AND result IS NULL",
        )
        .bind(key.scope())
        .bind(key.operation())
        .bind(key.idempotency_key())
        .bind(Json(encode_result(result)))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        ensure(updated == 1, "Command reservation could not be completed")?;
        self.reserved.remove(key);
        Ok(())
    }

    async fn append_audit(&mut self, event: &AuditEvent) -> Stored<()> {
        let (kind, user_id) = match &event.actor {
            Actor::User(user) => ("USER", Some(user.user_id.0)),
            Actor::System => ("SYSTEM", None),
        };
        sqlx::query(
            "INSERT INTO audit_events
               (event_id, schema_version, occurred_at, actor_kind, actor_user_id, action, target_type, target_id,
                request_id, correlation_id, outcome, details)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(event.id)
        .bind(AuditEvent::SCHEMA_VERSION)
        .bind(Timestamp(event.occurred_at))
        .bind(kind)
        .bind(user_id)
        .bind(event.action.name())
        .bind(event.target.kind)
        .bind(&event.target.id)
        .bind(event.trace.request_id)
        .bind(event.trace.correlation_id)
        .bind(AuditOutcome::Succeeded.name())
        .bind(Json(event.details.fields()))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    async fn enqueue_mail(&mut self, metadata: &MailPayloadMetadata, plaintext: &[u8], now: Instant) -> Stored<()> {
        outbox::enqueue(&mut self.sql, &*self.mail_crypto, metadata, plaintext, now).await
    }

    async fn site(&mut self, id: CareerSiteId) -> Stored<Option<CareerSite>> {
        crawl::site(&mut self.sql, id).await
    }

    async fn site_by_host(&mut self, host: &SiteHost) -> Stored<Option<CareerSite>> {
        crawl::site_by_host(&mut self.sql, host).await
    }

    async fn insert_site(&mut self, site: &NewCareerSite) -> Stored<SiteInsertion> {
        crawl::insert_site(&mut self.sql, site).await
    }

    async fn latest_crawl_history(&mut self, site_id: CareerSiteId) -> Stored<Option<CrawlHistory>> {
        crawl::latest_history(&mut self.sql, site_id).await
    }

    async fn acquire_crawl_lease(
        &mut self,
        site_id: CareerSiteId,
        owner: &str,
        now: Instant,
        ttl: Duration,
    ) -> Stored<bool> {
        crawl::acquire_lease(&mut self.sql, site_id, owner, now, ttl).await
    }

    async fn start_crawl(&mut self, site_id: CareerSiteId, started_at: Instant) -> Stored<CrawlRunId> {
        crawl::start_run(&mut self.sql, site_id, started_at).await
    }
}

fn encode_result(result: &StoredCommandResult) -> Value {
    let resource_ids: serde_json::Map<_, _> = result
        .resource_ids
        .iter()
        .map(|(name, id)| {
            let id = match id {
                CommandResourceId::Number(value) => json!({ "type": "number", "value": value }),
                CommandResourceId::Uuid(value) => json!({ "type": "uuid", "value": value.to_string() }),
            };
            (name.clone(), id)
        })
        .collect();
    json!({
        "version": result.version,
        "kind": result.kind,
        "outcome": result.outcome,
        "resourceIds": resource_ids,
    })
}

fn decode_result(value: &Value) -> Option<StoredCommandResult> {
    let envelope = value.as_object().filter(|envelope| envelope.len() == 4)?;
    let text = |name: &str| envelope.get(name)?.as_str().map(str::to_owned);
    let resource_ids = envelope
        .get("resourceIds")?
        .as_object()?
        .iter()
        .map(|(name, resource)| {
            let resource = resource.as_object().filter(|resource| resource.len() == 2)?;
            let value = resource.get("value")?;
            let id = match resource.get("type")?.as_str()? {
                "number" => CommandResourceId::Number(value.as_i64()?),
                "uuid" => CommandResourceId::Uuid(parse_uuid(value.as_str()?)?),
                _ => return None,
            };
            Some((name.clone(), id))
        })
        .collect::<Option<BTreeMap<_, _>>>()?;
    let version = envelope.get("version")?.as_i64()?.try_into().ok()?;
    Some(StoredCommandResult { version, kind: text("kind")?, outcome: text("outcome")?, resource_ids })
}
