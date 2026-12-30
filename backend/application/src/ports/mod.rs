mod discovery;
mod identity;
mod mail;
mod transaction;

use std::time::Duration;

use async_trait::async_trait;
use finds_domain::career::{CareerSite, CareerSiteId, SiteUrl, SourceProvider};
use finds_domain::crawl::{CrawlHistory, Snapshot, SyncPlan};
use finds_domain::posting::JobPosting;
use finds_domain::time::Instant;
use uuid::Uuid;

pub use discovery::*;
pub use identity::*;
pub use mail::*;
pub use transaction::*;

use crate::Result;
use crate::audit::SecurityEvent;
use crate::crawl::{CrawlChangeCounts, CrawlFailure, CrawlLease, CrawlRunId};

pub trait Clock: Send + Sync {
    /// The current time with at most microsecond precision, so stored values compare equal.
    fn now(&self) -> Instant;
}

/// Cryptographically secure bytes, unbiased bounded integers and unpredictable identifiers.
pub trait SecureRandom: Send + Sync {
    fn fill(&self, bytes: &mut [u8]);

    fn below(&self, bound: u32) -> u32;

    fn uuid(&self) -> Uuid;
}

/// Independent committed append, called after any business transaction exits. A denial boundary may
/// keep its denial status when this fails, but must never turn the denial into success.
#[async_trait]
pub trait SecurityEventLog: Send + Sync {
    async fn append(&self, event: &SecurityEvent) -> Result<()>;
}

#[async_trait]
pub trait SourceDiscovery: Send + Sync {
    async fn detect(&self, url: &SiteUrl) -> ProviderDiscovery;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderDiscovery {
    Detected(SourceProvider),
    Unsupported,
    Ambiguous(Vec<SourceProvider>),
    Failed(String),
}

#[async_trait]
pub trait SourceFetch: Send + Sync {
    async fn fetch(&self, site: &CareerSite) -> std::result::Result<Snapshot, CrawlFailure>;
}

#[async_trait]
pub trait CrawlStore: Send + Sync {
    async fn enabled_sites(&self) -> Result<Vec<CareerSite>>;

    async fn latest_history(&self, site_id: CareerSiteId) -> Result<Option<CrawlHistory>>;

    async fn site_postings(&self, site_id: CareerSiteId) -> Result<Vec<JobPosting>>;

    async fn fail_run(&self, run_id: CrawlRunId, failure: &CrawlFailure, finished_at: Instant) -> Result<()>;

    /// Atomically applies the plan and completes the run, provided the lease is still held.
    async fn complete_run(
        &self,
        run_id: CrawlRunId,
        lease: &CrawlLease,
        plan: &SyncPlan,
        fetched: usize,
        finished_at: Instant,
    ) -> Result<CrawlChangeCounts>;

    async fn release_lease(&self, lease: &CrawlLease) -> Result<()>;
}

#[async_trait]
pub trait Maintenance: Send + Sync {
    /// Terminates abandoned runs only; never fetches a source or removes a current lease.
    async fn expire_abandoned_runs(&self, now: Instant, started_before: Instant, limit: u32) -> Result<u64>;

    /// Deletes only expired ordinary command rows; audit rows are never eligible.
    async fn purge_expired_commands(&self, now: Instant, limit: u32) -> Result<u64>;
}

/// Only keyed, purpose-separated digests cross this boundary; never raw email, IP or device values.
#[derive(Clone, Debug)]
pub struct AuthRateBucket {
    pub key: KeyedIdentityHash,
    pub limit: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthRateDecision {
    Allowed,
    Limited { retry_after: Duration },
}

#[async_trait]
pub trait AuthRateLimit: Send + Sync {
    /// Atomically counts every bucket, including denied attempts, in a fixed 60-second window.
    async fn consume(&self, buckets: &[AuthRateBucket], now: Instant) -> Result<AuthRateDecision>;

    async fn purge_expired(&self, now: Instant, limit: u32) -> Result<u64>;
}
