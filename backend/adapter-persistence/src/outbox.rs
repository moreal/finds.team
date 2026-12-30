use std::time::Duration;

use async_trait::async_trait;
use finds_application::Result;
use finds_application::ports::*;
use finds_domain::text::is_blank;
use finds_domain::time::Instant;
use mail::{DeliveryResult, MailMessageId};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::timestamp::{Timestamp, at};
use crate::{Postgres, Stored, ensure, stored};

pub(crate) async fn enqueue(
    connection: &mut PgConnection,
    crypto: &dyn MailPayloadCrypto,
    metadata: &MailPayloadMetadata,
    plaintext: &[u8],
    now: Instant,
) -> Stored<()> {
    ensure(metadata.expires_at.truncated_to_micros() > now, "Mail payload must expire in the future")?;
    let payload = crypto.encrypt(metadata, plaintext)?;
    sqlx::query(
        "INSERT INTO mail_outbox
           (message_id, correlation_id, purpose, expires_at, created_at, payload_ciphertext, payload_nonce,
            key_version, next_attempt_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $5)",
    )
    .bind(metadata.id.0)
    .bind(metadata.correlation_id)
    .bind(metadata.purpose.name())
    .bind(Timestamp(metadata.expires_at))
    .bind(Timestamp(now))
    .bind(&payload.ciphertext)
    .bind(payload.nonce.as_slice())
    .bind(payload.key_version)
    .execute(connection)
    .await?;
    Ok(())
}

impl Postgres {
    async fn lease_mail(&self, owner: &str, now: Instant, ttl: Duration) -> Stored<Option<MailOutboxLease>> {
        let valid_owner = !is_blank(owner) && owner.len() <= 128 && !owner.contains(char::is_control);
        ensure(valid_owner && ttl >= Duration::from_millis(1), "Invalid mail lease")?;
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT * FROM mail_outbox
             WHERE (state = 'PENDING' OR (state = 'LEASED' AND lease_expires_at <= $1))
               AND next_attempt_at <= $1 AND expires_at > $1
             ORDER BY next_attempt_at, created_at, message_id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .bind(Timestamp(now))
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let nonce = row.try_get::<&[u8], _>("payload_nonce")?.try_into().ok();
        let metadata = MailPayloadMetadata {
            id: MailMessageId(row.try_get("message_id")?),
            purpose: stored(
                VerificationPurpose::from_name(row.try_get("purpose")?),
                "Unsupported stored mail purpose",
            )?,
            expires_at: at(&row, "expires_at")?,
            correlation_id: row.try_get("correlation_id")?,
        };
        let lease = MailOutboxLease {
            payload: EncryptedMailPayload::new(
                row.try_get("payload_ciphertext")?,
                stored(nonce, "Invalid stored mail payload")?,
                row.try_get("key_version")?,
            )?,
            token: Uuid::new_v4(),
            expires_at: now.saturating_add(ttl).truncated_to_micros().min(metadata.expires_at),
            recovered: row.try_get::<&str, _>("state")? == "LEASED",
            created_at: at(&row, "created_at")?,
            metadata,
        };
        sqlx::query(
            "UPDATE mail_outbox SET state = 'LEASED', lease_owner = $2, lease_token = $3, lease_expires_at = $4
             WHERE message_id = $1",
        )
        .bind(lease.metadata.id.0)
        .bind(owner)
        .bind(lease.token)
        .bind(Timestamp(lease.expires_at))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Some(lease))
    }

    async fn record_mail_attempt(
        &self,
        lease: &MailOutboxLease,
        result: &DeliveryResult,
        now: Instant,
    ) -> Stored<Option<u32>> {
        let (outcome, failure, retryable) = match result {
            DeliveryResult::Accepted { .. } => ("ACCEPTED", None, None),
            DeliveryResult::Rejected { failure, retryable, .. } => ("REJECTED", Some(failure.name()), Some(*retryable)),
            DeliveryResult::Indeterminate { failure, .. } => ("INDETERMINATE", Some(failure.name()), None),
        };
        let number: Option<i32> = sqlx::query_scalar(
            "WITH attempt AS (
               UPDATE mail_outbox SET attempt_count = attempt_count + 1
               WHERE message_id = $1 AND state = 'LEASED' AND lease_token = $2
                 AND lease_expires_at > $3 AND expires_at > $3
               RETURNING attempt_count)
             INSERT INTO mail_delivery_attempts
               (message_id, attempt_number, attempted_at, provider, outcome, failure, retryable,
                provider_receipt_fingerprint)
             SELECT $1, attempt_count, $3, $4, $5, $6, $7, $8 FROM attempt RETURNING attempt_number",
        )
        .bind(lease.metadata.id.0)
        .bind(lease.token)
        .bind(Timestamp(now))
        .bind(result.provider().as_str())
        .bind(outcome)
        .bind(failure)
        .bind(retryable)
        .bind(self.receipt_fingerprint(lease, result)?)
        .fetch_optional(&self.pool)
        .await?;
        Ok(number.map(i32::unsigned_abs))
    }

    async fn complete_mail(&self, lease: &MailOutboxLease, result: &DeliveryResult, now: Instant) -> Stored<bool> {
        ensure(!result.is_retryable(), "Retryable mail must be rescheduled")?;
        let state = match result {
            DeliveryResult::Accepted { .. } => "ACCEPTED",
            DeliveryResult::Rejected { .. } => "FAILED",
            DeliveryResult::Indeterminate { .. } => "INDETERMINATE",
        };
        let updated = sqlx::query(
            "UPDATE mail_outbox SET state = $4, completed_at = $3, provider = $5, provider_receipt_fingerprint = $6,
               payload_ciphertext = CASE WHEN $4 = 'INDETERMINATE' THEN payload_ciphertext END,
               payload_nonce = CASE WHEN $4 = 'INDETERMINATE' THEN payload_nonce END,
               lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
             WHERE message_id = $1 AND state = 'LEASED' AND lease_token = $2
               AND lease_expires_at > $3 AND expires_at > $3",
        )
        .bind(lease.metadata.id.0)
        .bind(lease.token)
        .bind(Timestamp(now))
        .bind(state)
        .bind(result.provider().as_str())
        .bind(self.receipt_fingerprint(lease, result)?)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(updated == 1)
    }

    async fn reschedule_mail(&self, lease: &MailOutboxLease, next_attempt_at: Instant, now: Instant) -> Stored<bool> {
        ensure(next_attempt_at >= now, "Next mail attempt must not be in the past")?;
        let updated = sqlx::query(
            "UPDATE mail_outbox SET state = 'PENDING', next_attempt_at = $4,
               lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
             WHERE message_id = $1 AND state = 'LEASED' AND lease_token = $2
               AND lease_expires_at > $3 AND expires_at > $3",
        )
        .bind(lease.metadata.id.0)
        .bind(lease.token)
        .bind(Timestamp(now))
        .bind(Timestamp(next_attempt_at))
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(updated == 1)
    }

    async fn redact_expired_mail(&self, now: Instant) -> Stored<u64> {
        let query = sqlx::query(
            "UPDATE mail_outbox SET state = 'EXPIRED', completed_at = $1,
               payload_ciphertext = NULL, payload_nonce = NULL,
               lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
             WHERE expires_at <= $1 AND payload_ciphertext IS NOT NULL",
        );
        Ok(query.bind(Timestamp(now)).execute(&self.pool).await?.rows_affected())
    }

    fn receipt_fingerprint(&self, lease: &MailOutboxLease, result: &DeliveryResult) -> Result<Option<String>> {
        match result {
            DeliveryResult::Accepted { provider, message_id } => {
                self.mail_crypto.fingerprint_receipt(provider, message_id, lease.payload.key_version).map(Some)
            }
            _ => Ok(None),
        }
    }
}

#[async_trait]
impl MailOutbox for Postgres {
    async fn lease_next(&self, owner: &str, now: Instant, ttl: Duration) -> Result<Option<MailOutboxLease>> {
        Ok(self.lease_mail(owner, now, ttl).await?)
    }

    async fn record_attempt(
        &self,
        lease: &MailOutboxLease,
        result: &DeliveryResult,
        now: Instant,
    ) -> Result<Option<u32>> {
        Ok(self.record_mail_attempt(lease, result, now).await?)
    }

    async fn complete(&self, lease: &MailOutboxLease, result: &DeliveryResult, now: Instant) -> Result<bool> {
        Ok(self.complete_mail(lease, result, now).await?)
    }

    async fn reschedule(&self, lease: &MailOutboxLease, next_attempt_at: Instant, now: Instant) -> Result<bool> {
        Ok(self.reschedule_mail(lease, next_attempt_at, now).await?)
    }

    async fn redact_expired(&self, now: Instant) -> Result<u64> {
        Ok(self.redact_expired_mail(now).await?)
    }
}
