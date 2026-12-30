use std::time::Duration;

use async_trait::async_trait;
use finds_application::Result;
use finds_application::crawl::{CrawlChangeCounts, CrawlFailure, CrawlLease, CrawlRunId};
use finds_application::ports::*;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::crawl::{CrawlHistory, CrawlOutcome, SyncPlan};
use finds_domain::posting::JobPosting;
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

use crate::timestamp::{Timestamp, at};
use crate::{Postgres, Stored, batch_limit, ensure, postings, stored};

pub(crate) fn career_site(row: &PgRow) -> Stored<CareerSite> {
    let interval = u64::try_from(row.try_get::<i64, _>("successful_interval_seconds")?).ok();
    let interval = Duration::from_secs(stored(interval, "Stored crawl interval is invalid")?);
    Ok(CareerSite::new(
        CareerSiteId::new(row.try_get("id")?)?,
        SiteUrl::parse(row.try_get("canonical_base_url")?)?,
        stored(SourceProvider::from_name(row.try_get("provider")?), "Stored source provider is unknown")?,
        row.try_get("display_name")?,
        CrawlSettings::new(interval, row.try_get("enabled")?)?,
        Some(row.try_get("slug")?),
    )?)
}

pub(crate) async fn site(connection: &mut PgConnection, id: CareerSiteId) -> Stored<Option<CareerSite>> {
    let query = sqlx::query("SELECT * FROM career_sites WHERE id = $1").bind(id.value());
    query.fetch_optional(connection).await?.as_ref().map(career_site).transpose()
}

pub(crate) async fn site_by_host(connection: &mut PgConnection, host: &SiteHost) -> Stored<Option<CareerSite>> {
    let query = sqlx::query("SELECT * FROM career_sites WHERE host = $1").bind(host.as_str());
    query.fetch_optional(connection).await?.as_ref().map(career_site).transpose()
}

pub(crate) async fn insert_site(connection: &mut PgConnection, site: &NewCareerSite) -> Stored<SiteInsertion> {
    let inserted = sqlx::query(
        "INSERT INTO career_sites
           (canonical_base_url, host, provider, display_name, enabled, successful_interval_seconds)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (host) DO NOTHING RETURNING *",
    )
    .bind(site.canonical_base_url.as_str())
    .bind(site.canonical_base_url.host().as_str())
    .bind(site.provider.name())
    .bind(&site.display_name)
    .bind(site.crawl_settings.enabled())
    .bind(site.crawl_settings.successful_interval().as_secs().cast_signed())
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(row) = inserted {
        return Ok(SiteInsertion::Inserted(career_site(&row)?));
    }
    let existing = site_by_host(connection, site.canonical_base_url.host()).await?;
    Ok(SiteInsertion::Duplicate(stored(existing, "Conflicting career site was not found")?))
}

pub(crate) async fn latest_history(
    connection: &mut PgConnection,
    site_id: CareerSiteId,
) -> Stored<Option<CrawlHistory>> {
    let row = sqlx::query(
        "SELECT latest.outcome, latest.finished_at, (
           SELECT count(*)::int4 FROM crawl_runs failed
           WHERE failed.career_site_id = $1 AND failed.outcome = 'FAILED' AND NOT EXISTS (
             SELECT 1 FROM crawl_runs success
             WHERE success.career_site_id = $1 AND success.outcome = 'SUCCESS'
               AND (success.finished_at, success.id) > (failed.finished_at, failed.id))
         ) AS failures
         FROM crawl_runs latest WHERE latest.career_site_id = $1 AND latest.outcome IS NOT NULL
         ORDER BY latest.finished_at DESC, latest.id DESC LIMIT 1",
    )
    .bind(site_id.value())
    .fetch_optional(connection)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let outcome = stored(CrawlOutcome::from_name(row.try_get("outcome")?), "Stored crawl outcome is unknown")?;
    let failures = match outcome {
        CrawlOutcome::Failed => row.try_get::<i32, _>("failures")?.unsigned_abs(),
        CrawlOutcome::Success => 0,
    };
    Ok(Some(CrawlHistory::new(outcome, at(&row, "finished_at")?, failures)?))
}

pub(crate) async fn acquire_lease(
    connection: &mut PgConnection,
    site_id: CareerSiteId,
    owner: &str,
    now: Instant,
    ttl: Duration,
) -> Stored<bool> {
    let acquired = sqlx::query(
        "INSERT INTO crawl_leases AS l (career_site_id, owner, acquired_at, expires_at) VALUES ($1, $2, $3, $4)
         ON CONFLICT (career_site_id) DO UPDATE SET
           owner = excluded.owner, acquired_at = excluded.acquired_at, expires_at = excluded.expires_at
         WHERE l.expires_at <= excluded.acquired_at",
    )
    .bind(site_id.value())
    .bind(owner)
    .bind(Timestamp(now))
    .bind(Timestamp(now.saturating_add(ttl)))
    .execute(connection)
    .await?
    .rows_affected();
    Ok(acquired == 1)
}

pub(crate) async fn start_run(
    connection: &mut PgConnection,
    site_id: CareerSiteId,
    started_at: Instant,
) -> Stored<CrawlRunId> {
    let id = sqlx::query_scalar("INSERT INTO crawl_runs (career_site_id, started_at) VALUES ($1, $2) RETURNING id")
        .bind(site_id.value())
        .bind(Timestamp(started_at))
        .fetch_one(connection)
        .await?;
    Ok(CrawlRunId::new(id)?)
}

pub(crate) fn counts(row: &PgRow) -> Stored<CrawlChangeCounts> {
    Ok(CrawlChangeCounts {
        fetched: row.try_get("fetched_count")?,
        inserted: row.try_get("inserted_count")?,
        updated: row.try_get("updated_count")?,
        touched: row.try_get("touched_count")?,
        missing: row.try_get("missing_count")?,
        closed: row.try_get("closed_count")?,
        reopened: row.try_get("reopened_count")?,
    })
}

fn count(changes: usize) -> Stored<i32> {
    stored(i32::try_from(changes).ok(), "Crawl has too many changes")
}

impl Postgres {
    async fn load_enabled_sites(&self) -> Stored<Vec<CareerSite>> {
        let query = sqlx::query("SELECT * FROM career_sites WHERE enabled ORDER BY id");
        query.fetch_all(&self.pool).await?.iter().map(career_site).collect()
    }

    async fn load_history(&self, site_id: CareerSiteId) -> Stored<Option<CrawlHistory>> {
        latest_history(&mut *self.pool.acquire().await?, site_id).await
    }

    async fn record_failure(&self, run_id: CrawlRunId, failure: &CrawlFailure, finished_at: Instant) -> Stored<()> {
        let updated = sqlx::query(
            "UPDATE crawl_runs SET finished_at = $2, outcome = 'FAILED', failure_code = $3, failure_message = $4
             WHERE id = $1 AND finished_at IS NULL",
        )
        .bind(run_id.value())
        .bind(Timestamp(finished_at))
        .bind(failure.code.name())
        .bind(failure.message())
        .execute(&self.pool)
        .await?
        .rows_affected();
        ensure(updated == 1, "Crawl run was missing or already completed")
    }

    async fn apply_plan(
        &self,
        run_id: CrawlRunId,
        lease: &CrawlLease,
        plan: &SyncPlan,
        fetched: usize,
        finished_at: Instant,
    ) -> Stored<CrawlChangeCounts> {
        let mut transaction = self.pool.begin().await?;
        let run = sqlx::query("SELECT * FROM crawl_runs WHERE id = $1 FOR UPDATE")
            .bind(run_id.value())
            .fetch_optional(&mut *transaction)
            .await?;
        let run = stored(run, "Crawl run does not exist")?;
        match run.try_get::<Option<&str>, _>("outcome")? {
            None => {}
            Some("SUCCESS") => return counts(&run),
            Some(_) => return ensure(false, "Crawl run already failed").map(|()| CrawlChangeCounts::default()),
        }
        // An expired worker's run stays pending until maintenance, so the run alone is no fence.
        // Holding the lease row keeps another worker from taking over before this commits.
        let held: Option<(String, Timestamp)> =
            sqlx::query_as("SELECT owner, expires_at FROM crawl_leases WHERE career_site_id = $1 FOR UPDATE")
                .bind(lease.site_id.value())
                .fetch_optional(&mut *transaction)
                .await?;
        let owned = held.is_some_and(|(owner, expires_at)| owner == lease.owner && expires_at.0 > finished_at);
        let site_id: i64 = run.try_get("career_site_id")?;
        ensure(
            owned && site_id == lease.site_id.value() && finished_at < lease.expires_at,
            "Crawl lease no longer owns completion",
        )?;

        postings::apply(&mut transaction, lease.site_id, plan).await?;
        let counts = CrawlChangeCounts {
            fetched: count(fetched)?,
            inserted: count(plan.insert.len())?,
            updated: count(plan.update.len())?,
            touched: count(plan.touch.len())?,
            missing: count(plan.mark_missing.len())?,
            closed: count(plan.close.len())?,
            reopened: count(plan.reopen.len())?,
        };
        sqlx::query(
            "UPDATE crawl_runs SET finished_at = $2, outcome = 'SUCCESS', fetched_count = $3, inserted_count = $4,
               updated_count = $5, touched_count = $6, missing_count = $7, closed_count = $8, reopened_count = $9
             WHERE id = $1",
        )
        .bind(run_id.value())
        .bind(Timestamp(finished_at))
        .bind(counts.fetched)
        .bind(counts.inserted)
        .bind(counts.updated)
        .bind(counts.touched)
        .bind(counts.missing)
        .bind(counts.closed)
        .bind(counts.reopened)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(counts)
    }

    async fn delete_lease(&self, lease: &CrawlLease) -> Stored<()> {
        sqlx::query("DELETE FROM crawl_leases WHERE career_site_id = $1 AND owner = $2")
            .bind(lease.site_id.value())
            .bind(&lease.owner)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn fail_abandoned_runs(&self, now: Instant, started_before: Instant, limit: u32) -> Stored<u64> {
        ensure(started_before <= now, "Abandoned runs must have started in the past")?;
        // Only a lease acquired for this very run keeps it alive; a newer one belongs to another.
        let query = sqlx::query(
            "WITH abandoned AS (
               SELECT r.id FROM crawl_runs r
               WHERE r.finished_at IS NULL AND r.started_at <= $1 AND NOT EXISTS (
                 SELECT 1 FROM crawl_leases l
                 WHERE l.career_site_id = r.career_site_id AND l.acquired_at <= r.started_at AND l.expires_at > $2)
               ORDER BY r.started_at, r.id LIMIT $3 FOR UPDATE OF r SKIP LOCKED)
             UPDATE crawl_runs r SET finished_at = $2, outcome = 'FAILED', failure_code = 'LEASE_EXPIRED',
               failure_message = 'Crawl lease expired before completion'
             FROM abandoned a WHERE r.id = a.id AND r.finished_at IS NULL",
        );
        let query = query.bind(Timestamp(started_before)).bind(Timestamp(now)).bind(batch_limit(limit)?);
        Ok(query.execute(&self.pool).await?.rows_affected())
    }

    async fn delete_expired_commands(&self, now: Instant, limit: u32) -> Stored<u64> {
        let query = sqlx::query(
            "WITH expired AS (
               SELECT scope, operation, idempotency_key FROM command_requests
               WHERE retention = 'ORDINARY' AND expires_at <= $1
               ORDER BY expires_at, scope, operation, idempotency_key LIMIT $2 FOR UPDATE SKIP LOCKED)
             DELETE FROM command_requests c USING expired e
             WHERE (c.scope, c.operation, c.idempotency_key) = (e.scope, e.operation, e.idempotency_key)
               AND c.retention = 'ORDINARY' AND c.expires_at <= $1",
        );
        let query = query.bind(Timestamp(now)).bind(batch_limit(limit)?);
        Ok(query.execute(&self.pool).await?.rows_affected())
    }
}

#[async_trait]
impl CrawlStore for Postgres {
    async fn enabled_sites(&self) -> Result<Vec<CareerSite>> {
        Ok(self.load_enabled_sites().await?)
    }

    async fn latest_history(&self, site_id: CareerSiteId) -> Result<Option<CrawlHistory>> {
        Ok(self.load_history(site_id).await?)
    }

    async fn site_postings(&self, site_id: CareerSiteId) -> Result<Vec<JobPosting>> {
        Ok(self.load_site_postings(site_id).await?)
    }

    async fn fail_run(&self, run_id: CrawlRunId, failure: &CrawlFailure, finished_at: Instant) -> Result<()> {
        Ok(self.record_failure(run_id, failure, finished_at).await?)
    }

    async fn complete_run(
        &self,
        run_id: CrawlRunId,
        lease: &CrawlLease,
        plan: &SyncPlan,
        fetched: usize,
        finished_at: Instant,
    ) -> Result<CrawlChangeCounts> {
        Ok(self.apply_plan(run_id, lease, plan, fetched, finished_at).await?)
    }

    async fn release_lease(&self, lease: &CrawlLease) -> Result<()> {
        Ok(self.delete_lease(lease).await?)
    }
}

#[async_trait]
impl Maintenance for Postgres {
    async fn expire_abandoned_runs(&self, now: Instant, started_before: Instant, limit: u32) -> Result<u64> {
        Ok(self.fail_abandoned_runs(now, started_before, limit).await?)
    }

    async fn purge_expired_commands(&self, now: Instant, limit: u32) -> Result<u64> {
        Ok(self.delete_expired_commands(now, limit).await?)
    }
}
