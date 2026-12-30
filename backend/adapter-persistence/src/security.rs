use std::time::Duration;

use async_trait::async_trait;
use finds_application::Result;
use finds_application::audit::SecurityEvent;
use finds_application::ports::*;
use finds_domain::time::Instant;
use serde_json::json;
use sqlx::types::Json;

use crate::timestamp::Timestamp;
use crate::{Postgres, StoreError, Stored, batch_limit, ensure};

const WINDOW: Duration = Duration::from_secs(60);

#[async_trait]
impl SecurityEventLog for Postgres {
    async fn append(&self, event: &SecurityEvent) -> Result<()> {
        sqlx::query(
            "INSERT INTO security_events
               (event_id, schema_version, occurred_at, actor_user_id, action, target_type, target_id, request_id,
                correlation_id, details)
             VALUES ($1, 1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(event.id)
        .bind(Timestamp(event.occurred_at))
        .bind(event.actor_user_id.map(|id| id.0))
        .bind(event.action.name())
        .bind(event.career_site_id.map(|_| "career_site"))
        .bind(event.career_site_id.map(|id| id.value().to_string()))
        .bind(event.trace.request_id)
        .bind(event.trace.correlation_id)
        .bind(Json(json!({ "reason": event.action.reason() })))
        .execute(&self.pool)
        .await
        .map_err(StoreError::from)?;
        Ok(())
    }
}

fn sort_into_lock_order(buckets: &mut [(String, u32)]) {
    buckets.sort();
}

impl Postgres {
    async fn consume_budgets(&self, buckets: &[AuthRateBucket], now: Instant) -> Stored<AuthRateDecision> {
        let mut keyed: Vec<(String, u32)> = buckets
            .iter()
            .map(|bucket| (format!("v{}:{}", bucket.key.pepper_version, hex::encode(bucket.key.bytes)), bucket.limit))
            .collect();
        sort_into_lock_order(&mut keyed);
        ensure((1..=3).contains(&keyed.len()), "Invalid authentication budget set")?;
        ensure(keyed.windows(2).all(|pair| pair[0].0 != pair[1].0), "Duplicate authentication budget")?;
        let mut transaction = self.pool.begin().await?;
        let mut retry_after = None;
        for (key, limit) in keyed {
            let (attempts, expires_at): (i32, Timestamp) = sqlx::query_as(
                "INSERT INTO auth_rate_buckets AS b (bucket_key, attempts, expires_at) VALUES ($1, 1, $2)
                 ON CONFLICT (bucket_key) DO UPDATE SET
                   attempts = CASE WHEN b.expires_at <= $3 THEN 1 ELSE least(b.attempts + 1, 1001) END,
                   expires_at = CASE WHEN b.expires_at <= $3 THEN excluded.expires_at ELSE b.expires_at END
                 RETURNING attempts, expires_at",
            )
            .bind(key)
            .bind(Timestamp(now.saturating_add(WINDOW)))
            .bind(Timestamp(now))
            .fetch_one(&mut *transaction)
            .await?;
            if attempts.unsigned_abs() > limit {
                let seconds = expires_at.0.since(now).as_millis().div_ceil(1000).clamp(1, 60);
                retry_after = retry_after.max(Some(Duration::from_secs(seconds as u64)));
            }
        }
        transaction.commit().await?;
        Ok(retry_after.map_or(AuthRateDecision::Allowed, |retry_after| AuthRateDecision::Limited { retry_after }))
    }

    async fn purge_budgets(&self, now: Instant, limit: u32) -> Stored<u64> {
        let query = sqlx::query(
            "DELETE FROM auth_rate_buckets WHERE bucket_key IN (
               SELECT bucket_key FROM auth_rate_buckets WHERE expires_at <= $1
               ORDER BY expires_at, bucket_key LIMIT $2 FOR UPDATE SKIP LOCKED)",
        );
        let query = query.bind(Timestamp(now)).bind(batch_limit(limit)?);
        Ok(query.execute(&self.pool).await?.rows_affected())
    }
}

#[async_trait]
impl AuthRateLimit for Postgres {
    async fn consume(&self, buckets: &[AuthRateBucket], now: Instant) -> Result<AuthRateDecision> {
        Ok(self.consume_budgets(buckets, now).await?)
    }

    async fn purge_expired(&self, now: Instant, limit: u32) -> Result<u64> {
        Ok(self.purge_budgets(now, limit).await?)
    }
}
