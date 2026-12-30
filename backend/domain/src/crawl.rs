use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::career::{CareerSiteId, CrawlSettings};
use crate::posting::{JobPosting, JobPostingId, PostingStatus, RawPosting};
use crate::time::Instant;
use crate::uri::SiteHost;
use crate::{Invalid, require};

crate::named_enum! {
    pub enum CrawlOutcome {
        Success => "SUCCESS",
        Failed => "FAILED",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrawlHistory {
    last_outcome: CrawlOutcome,
    finished_at: Instant,
    consecutive_failures: u32,
}

impl CrawlHistory {
    pub fn new(last_outcome: CrawlOutcome, finished_at: Instant, consecutive_failures: u32) -> Result<Self, Invalid> {
        match last_outcome {
            CrawlOutcome::Success => {
                require(consecutive_failures == 0, "Successful crawl history must reset consecutive failures")?
            }
            CrawlOutcome::Failed => {
                require(consecutive_failures >= 1, "Failed crawl history must have at least one consecutive failure")?
            }
        }
        Ok(Self { last_outcome, finished_at, consecutive_failures })
    }

    pub fn last_outcome(self) -> CrawlOutcome {
        self.last_outcome
    }

    pub fn finished_at(self) -> Instant {
        self.finished_at
    }

    pub fn consecutive_failures(self) -> u32 {
        self.consecutive_failures
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    delays: Vec<Duration>,
    last: Duration,
}

impl RetryPolicy {
    pub fn new(delays: Vec<Duration>) -> Result<Self, Invalid> {
        let last = *delays.last().ok_or(Invalid("Retry policy must contain a delay"))?;
        require(delays.iter().all(|delay| !delay.is_zero()), "Retry delays must be positive")?;
        require(delays.is_sorted(), "Retry delays must not decrease")?;
        Ok(Self { delays, last })
    }

    pub fn delays(&self) -> &[Duration] {
        &self.delays
    }

    pub fn delay_for(&self, failure_count: u32) -> Duration {
        let index = failure_count.saturating_sub(1) as usize;
        self.delays.get(index).copied().unwrap_or(self.last)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrawlDueReason {
    NeverCrawled,
    SuccessIntervalElapsed,
    RetryBackoffElapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrawlEligibility {
    Due(CrawlDueReason),
    NotDue { next_eligible_at: Instant },
    Disabled,
}

pub fn decide_crawl_eligibility(
    settings: CrawlSettings,
    history: Option<CrawlHistory>,
    retry_policy: &RetryPolicy,
    now: Instant,
) -> CrawlEligibility {
    if !settings.enabled() {
        return CrawlEligibility::Disabled;
    }
    let Some(history) = history else {
        return CrawlEligibility::Due(CrawlDueReason::NeverCrawled);
    };
    let (delay, reason) = match history.last_outcome {
        CrawlOutcome::Success => (settings.successful_interval(), CrawlDueReason::SuccessIntervalElapsed),
        CrawlOutcome::Failed => {
            (retry_policy.delay_for(history.consecutive_failures), CrawlDueReason::RetryBackoffElapsed)
        }
    };
    let next_eligible_at = history.finished_at.saturating_add(delay);
    if now < next_eligible_at { CrawlEligibility::NotDue { next_eligible_at } } else { CrawlEligibility::Due(reason) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub career_site_id: CareerSiteId,
    pub site_host: SiteHost,
    pub fetched_at: Instant,
    pub postings: Vec<RawPosting>,
    pub source_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClosePolicy {
    misses_before_close: u32,
}

impl ClosePolicy {
    pub fn new(misses_before_close: u32) -> Result<Self, Invalid> {
        require(misses_before_close >= 1, "Close policy must allow at least one miss")?;
        Ok(Self { misses_before_close })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingRef {
    pub id: JobPostingId,
    pub external_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPosting {
    pub raw: RawPosting,
    pub content_hash: String,
    pub observed_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingUpdate {
    pub posting: PostingRef,
    pub raw: RawPosting,
    pub content_hash: String,
    pub observed_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingTouch {
    pub posting: PostingRef,
    pub observed_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingMiss {
    pub posting: PostingRef,
    pub consecutive_misses: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingClosure {
    pub posting: PostingRef,
    pub closed_at: Instant,
    pub consecutive_misses: u32,
}

/// Operations ordered by external key. Every insert, update, touch and reopen resets misses to zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub insert: Vec<NewPosting>,
    pub update: Vec<PostingUpdate>,
    pub touch: Vec<PostingTouch>,
    pub mark_missing: Vec<PostingMiss>,
    pub close: Vec<PostingClosure>,
    pub reopen: Vec<PostingUpdate>,
}

impl SyncPlan {
    pub fn operation_count(&self) -> usize {
        self.insert.len()
            + self.update.len()
            + self.touch.len()
            + self.mark_missing.len()
            + self.close.len()
            + self.reopen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.operation_count() == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconciliationError {
    SuspiciousEmptySnapshot,
    DuplicateExternalKey(String),
    WrongCareerSite { expected: CareerSiteId, actual: CareerSiteId },
    WrongPostingHost { expected: SiteHost, actual: SiteHost, external_key: String },
}

pub fn reconcile(
    existing: &[JobPosting],
    snapshot: &Snapshot,
    policy: ClosePolicy,
    now: Instant,
) -> Result<SyncPlan, ReconciliationError> {
    let mut counts = HashMap::<&str, usize>::new();
    for posting in &snapshot.postings {
        *counts.entry(posting.external_key()).or_default() += 1;
    }
    if let Some(duplicate) = snapshot.postings.iter().find(|posting| counts[posting.external_key()] > 1) {
        return Err(ReconciliationError::DuplicateExternalKey(duplicate.external_key().to_owned()));
    }
    if let Some(posting) = existing.iter().find(|posting| posting.career_site_id != snapshot.career_site_id) {
        return Err(ReconciliationError::WrongCareerSite {
            expected: snapshot.career_site_id,
            actual: posting.career_site_id,
        });
    }
    if let Some(posting) = snapshot.postings.iter().find(|posting| *posting.canonical_url.host() != snapshot.site_host)
    {
        return Err(ReconciliationError::WrongPostingHost {
            expected: snapshot.site_host.clone(),
            actual: posting.canonical_url.host().clone(),
            external_key: posting.external_key().to_owned(),
        });
    }
    if snapshot.postings.is_empty() && existing.iter().any(|posting| posting.status() == PostingStatus::Open) {
        return Err(ReconciliationError::SuspiciousEmptySnapshot);
    }

    let existing_by_key: HashMap<_, _> = existing.iter().map(|posting| (posting.raw.external_key(), posting)).collect();
    let snapshot_keys: HashSet<_> = snapshot.postings.iter().map(RawPosting::external_key).collect();
    let mut plan = SyncPlan::default();

    let mut observed: Vec<_> = snapshot.postings.iter().collect();
    observed.sort_by(|left, right| left.external_key().cmp(right.external_key()));
    for raw in observed {
        let content_hash = raw.content_hash();
        let Some(persisted) = existing_by_key.get(raw.external_key()) else {
            plan.insert.push(NewPosting { raw: raw.clone(), content_hash, observed_at: now });
            continue;
        };
        let posting = persisted.reference();
        if persisted.status() == PostingStatus::Closed {
            plan.reopen.push(PostingUpdate { posting, raw: raw.clone(), content_hash, observed_at: now });
        } else if persisted.content_hash() != content_hash {
            plan.update.push(PostingUpdate { posting, raw: raw.clone(), content_hash, observed_at: now });
        } else {
            plan.touch.push(PostingTouch { posting, observed_at: now });
        }
    }

    let mut absent: Vec<_> = existing
        .iter()
        .filter(|posting| {
            posting.status() == PostingStatus::Open && !snapshot_keys.contains(posting.raw.external_key())
        })
        .collect();
    absent.sort_by(|left, right| left.raw.external_key().cmp(right.raw.external_key()));
    for persisted in absent {
        let consecutive_misses = persisted.consecutive_misses.saturating_add(1).min(i32::MAX as u32);
        let posting = persisted.reference();
        if consecutive_misses >= policy.misses_before_close {
            plan.close.push(PostingClosure { posting, closed_at: now, consecutive_misses });
        } else {
            plan.mark_missing.push(PostingMiss { posting, consecutive_misses });
        }
    }
    Ok(plan)
}
