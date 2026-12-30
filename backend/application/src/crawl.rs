use std::sync::Arc;
use std::time::Duration;

use finds_domain::Invalid;
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::crawl::*;
use finds_domain::text::{is_blank, trim};
use finds_domain::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::actor::{Actor, SessionPrincipal};
use crate::audit::{AuditAction, AuditDetails, AuditEvent, AuditTarget, SecurityEvent, SecurityEventAction};
use crate::command::*;
use crate::identity::authorize_administrator;
use crate::ports::{Clock, CrawlStore, SecurityEventLog, SourceFetch, Transaction, Transactions};
use crate::{Error, Result, require};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CrawlRunId(i64);

impl CrawlRunId {
    pub fn new(value: i64) -> std::result::Result<Self, Invalid> {
        require(value > 0, "Crawl-run ID must be positive")?;
        Ok(Self(value))
    }

    pub fn value(self) -> i64 {
        self.0
    }
}

finds_domain::named_enum! {
    pub enum CrawlFailureCode {
        LeaseExpired => "LEASE_EXPIRED",
        Cancelled => "CANCELLED",
        SourceFetchFailed => "SOURCE_FETCH_FAILED",
        RobotsDenied => "ROBOTS_DENIED",
        RobotsUnavailable => "ROBOTS_UNAVAILABLE",
        Timeout => "TIMEOUT",
        ParseFailed => "PARSE_FAILED",
        SuspiciousSnapshot => "SUSPICIOUS_SNAPSHOT",
        WrongSite => "WRONG_SITE",
        WrongPostingHost => "WRONG_POSTING_HOST",
        DuplicateExternalKey => "DUPLICATE_EXTERNAL_KEY",
        PersistenceFailed => "PERSISTENCE_FAILED",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlFailure {
    pub code: CrawlFailureCode,
    message: String,
}

impl CrawlFailure {
    /// Keeps the message on one line and at most 1000 characters.
    pub fn new(code: CrawlFailureCode, message: impl AsRef<str>) -> Self {
        let line = message.as_ref().split(['\r', '\n']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
        Self { code, message: trim(&line).chars().take(1000).collect() }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrawlChangeCounts {
    pub fetched: i32,
    pub inserted: i32,
    pub updated: i32,
    pub touched: i32,
    pub missing: i32,
    pub closed: i32,
    pub reopened: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlStatus {
    pub site_id: CareerSiteId,
    pub run_id: Option<CrawlRunId>,
    pub outcome: Option<CrawlOutcome>,
    pub finished_at: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlRunView {
    pub id: CrawlRunId,
    pub site_id: CareerSiteId,
    pub started_at: Instant,
    pub finished_at: Option<Instant>,
    pub outcome: Option<CrawlOutcome>,
    pub counts: CrawlChangeCounts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlSummary {
    pub outcome: Option<CrawlOutcome>,
    pub finished_at: Option<Instant>,
}

/// A per-reservation fence, carried from the committed reservation to the atomic completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlLease {
    pub site_id: CareerSiteId,
    pub owner: String,
    pub expires_at: Instant,
}

#[derive(Clone, Debug)]
pub enum CrawlTrigger {
    /// Subject to the site's crawl interval and retry backoff.
    Scheduled,
    /// Requires a live, recently authenticated administrator and is audited.
    Manual(SessionPrincipal),
}

#[derive(Clone, Debug)]
pub struct CrawlSiteCommand {
    pub site_id: CareerSiteId,
    pub trigger: CrawlTrigger,
    pub metadata: CommandMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrawlSiteResult {
    Triggered(CrawlRunId),
    Forbidden,
    IdempotencyConflict,
    NotFound,
    NotDue { next_eligible_at: Instant },
    Disabled,
    Busy,
    Failed(CrawlRunId, CrawlFailure),
    Succeeded(CrawlRunId, CrawlChangeCounts),
    InfrastructureFailure(String),
}

#[derive(Clone, Debug)]
pub struct CrawlPolicy {
    pub retry: RetryPolicy,
    pub close: ClosePolicy,
    pub lease_owner: String,
    pub lease_ttl: Duration,
}

impl CrawlPolicy {
    pub fn validated(self) -> std::result::Result<Self, Invalid> {
        require(!is_blank(&self.lease_owner), "Lease owner must not be blank")?;
        require(!self.lease_ttl.is_zero(), "Lease TTL must be positive")?;
        Ok(self)
    }
}

pub struct CrawlSite {
    pub store: Arc<dyn CrawlStore>,
    pub source: Arc<dyn SourceFetch>,
    pub clock: Arc<dyn Clock>,
    pub transactions: Arc<dyn Transactions>,
    pub security_events: Arc<dyn SecurityEventLog>,
    pub policy: CrawlPolicy,
    /// Ends source fetches early and records their runs as cancelled.
    pub shutdown: CancellationToken,
}

enum Reservation {
    /// Nothing to crawl: a replay, or a result that must not discard the transaction.
    Answered(CrawlSiteResult),
    /// Nothing was changed, so the pending command reservation is rolled back.
    Rejected(CrawlSiteResult),
    Started {
        site: Box<CareerSite>,
        run_id: CrawlRunId,
        lease: CrawlLease,
    },
}

const OPERATION: &str = "crawl.trigger";

impl CrawlSite {
    /// The reservation commits the run, lease, audit event and semantic result before any source
    /// I/O starts. A manual trigger therefore answers `Triggered` whatever the crawl's outcome.
    pub async fn execute(&self, command: &CrawlSiteCommand) -> Result<CrawlSiteResult> {
        let reservation = match self.reserve(command).await {
            Ok(reservation) => reservation,
            Err(error) => return Ok(CrawlSiteResult::InfrastructureFailure(single_line(&error))),
        };
        match reservation {
            Reservation::Answered(result) | Reservation::Rejected(result) => {
                if result == CrawlSiteResult::Forbidden {
                    self.record_denial(command).await?;
                }
                Ok(result)
            }
            Reservation::Started { site, run_id, lease } => {
                let completed = self.crawl(&site, run_id, &lease).await;
                if let Err(error) = self.store.release_lease(&lease).await {
                    tracing::warn!(%error, "Crawl lease was not released");
                }
                match command.trigger {
                    CrawlTrigger::Manual(_) => Ok(CrawlSiteResult::Triggered(run_id)),
                    CrawlTrigger::Scheduled => Ok(completed),
                }
            }
        }
    }

    async fn record_denial(&self, command: &CrawlSiteCommand) -> Result<()> {
        let actor_user_id = match &command.trigger {
            CrawlTrigger::Manual(principal) => Some(principal.actor.user_id),
            CrawlTrigger::Scheduled => None,
        };
        self.security_events
            .append(&SecurityEvent {
                actor_user_id,
                career_site_id: Some(command.site_id),
                ..SecurityEvent::anonymous(SecurityEventAction::CrawlDenied, self.clock.now(), command.metadata.trace)
            })
            .await
    }

    async fn reserve(&self, command: &CrawlSiteCommand) -> Result<Reservation> {
        let mut tx = self.transactions.begin().await?;
        let reservation = self.reserve_in(&mut *tx, command).await?;
        if !matches!(reservation, Reservation::Rejected(_)) {
            tx.commit().await?;
        }
        Ok(reservation)
    }

    async fn reserve_in(&self, tx: &mut dyn Transaction, command: &CrawlSiteCommand) -> Result<Reservation> {
        let (scope, trigger, retention) = match &command.trigger {
            CrawlTrigger::Scheduled => ("SYSTEM:crawl_scheduler".to_owned(), "SCHEDULED", CommandRetention::Ordinary),
            CrawlTrigger::Manual(principal) => {
                if !authorize_administrator(tx, principal, &*self.clock).await? {
                    return Ok(Reservation::Rejected(CrawlSiteResult::Forbidden));
                }
                (principal.actor.user_id.0.to_string(), "MANUAL", CommandRetention::Audit)
            }
        };
        let now = self.clock.now();
        let key = CommandRequestKey::new(scope, OPERATION, command.metadata.idempotency_key)?;
        let semantics = Semantics::fields([("siteId", command.site_id.value().into()), ("trigger", trigger.into())]);
        let request = CommandRequest { key: key.clone(), request_hash: semantics.hash(), created_at: now, retention };
        match tx.reserve_command(&request).await? {
            CommandReservation::Reserved => {}
            CommandReservation::Conflict => {
                return Ok(Reservation::Answered(CrawlSiteResult::IdempotencyConflict));
            }
            CommandReservation::Replay(stored) => {
                let ("TRIGGERED", CommandResourceId::Number(id)) = stored.resource_of(OPERATION, "crawl_run")? else {
                    return Err(Error::UnsupportedCommandResult);
                };
                return Ok(Reservation::Answered(CrawlSiteResult::Triggered(CrawlRunId::new(id)?)));
            }
        }

        let Some(site) = tx.site(command.site_id).await? else {
            return Ok(Reservation::Rejected(CrawlSiteResult::NotFound));
        };
        let history = match command.trigger {
            CrawlTrigger::Scheduled => tx.latest_crawl_history(site.id).await?,
            CrawlTrigger::Manual(_) => None,
        };
        match decide_crawl_eligibility(site.crawl_settings, history, &self.policy.retry, now) {
            CrawlEligibility::Due(_) => {}
            CrawlEligibility::NotDue { next_eligible_at } => {
                return Ok(Reservation::Rejected(CrawlSiteResult::NotDue { next_eligible_at }));
            }
            CrawlEligibility::Disabled => return Ok(Reservation::Rejected(CrawlSiteResult::Disabled)),
        }

        let lease = CrawlLease {
            site_id: site.id,
            owner: format!("{}:{}", self.policy.lease_owner, Uuid::new_v4()),
            expires_at: now.saturating_add(self.policy.lease_ttl),
        };
        if !tx.acquire_crawl_lease(site.id, &lease.owner, now, self.policy.lease_ttl).await? {
            return Ok(Reservation::Rejected(CrawlSiteResult::Busy));
        }
        let run_id = tx.start_crawl(site.id, now).await?;
        if let CrawlTrigger::Manual(principal) = &command.trigger {
            tx.append_audit(&AuditEvent {
                id: Uuid::new_v4(),
                occurred_at: now,
                actor: Actor::User(principal.actor.clone()),
                action: AuditAction::ManualCrawlTriggered,
                target: AuditTarget::crawl_run(run_id),
                trace: command.metadata.trace,
                details: AuditDetails::default(),
            })
            .await?;
        }
        let result = StoredCommandResult::new(OPERATION, "TRIGGERED")
            .with_resource("crawl_run", CommandResourceId::Number(run_id.value()));
        tx.complete_command(&key, &result).await?;
        Ok(Reservation::Started { site: Box::new(site), run_id, lease })
    }

    async fn crawl(&self, site: &CareerSite, run_id: CrawlRunId, lease: &CrawlLease) -> CrawlSiteResult {
        let fetched = tokio_util::future::FutureExt::with_cancellation_token(self.source.fetch(site), &self.shutdown);
        let result = match fetched.await {
            Some(Ok(snapshot)) => match identity_failure(&snapshot, site) {
                Some(failure) => Err(failure),
                None => self.synchronize(site, run_id, lease, &snapshot).await,
            },
            Some(Err(failure)) => Err(failure),
            None => Err(CrawlFailure::new(CrawlFailureCode::Cancelled, "Crawl was cancelled")),
        };
        let failure = match result {
            Ok(counts) => return CrawlSiteResult::Succeeded(run_id, counts),
            Err(failure) => failure,
        };
        if let Err(error) = self.store.fail_run(run_id, &failure, self.clock.now()).await {
            return CrawlSiteResult::InfrastructureFailure(single_line(&error));
        }
        match failure.code {
            CrawlFailureCode::PersistenceFailed => CrawlSiteResult::InfrastructureFailure(failure.message),
            _ => CrawlSiteResult::Failed(run_id, failure),
        }
    }

    async fn synchronize(
        &self,
        site: &CareerSite,
        run_id: CrawlRunId,
        lease: &CrawlLease,
        snapshot: &Snapshot,
    ) -> std::result::Result<CrawlChangeCounts, CrawlFailure> {
        let persistence_failure =
            |error: Error| CrawlFailure::new(CrawlFailureCode::PersistenceFailed, error.to_string());
        let existing = self.store.site_postings(site.id).await.map_err(persistence_failure)?;
        let plan =
            reconcile(&existing, snapshot, self.policy.close, self.clock.now()).map_err(reconciliation_failure)?;
        self.store
            .complete_run(run_id, lease, &plan, snapshot.postings.len(), self.clock.now())
            .await
            .map_err(persistence_failure)
    }
}

fn single_line(error: &Error) -> String {
    CrawlFailure::new(CrawlFailureCode::PersistenceFailed, error.to_string()).message
}

fn identity_failure(snapshot: &Snapshot, site: &CareerSite) -> Option<CrawlFailure> {
    if snapshot.career_site_id != site.id {
        let (actual, expected) = (snapshot.career_site_id.value(), site.id.value());
        let message = format!("Snapshot belongs to career site {actual}, expected {expected}");
        return Some(CrawlFailure::new(CrawlFailureCode::WrongSite, message));
    }
    let expected = site.canonical_base_url.host();
    (snapshot.site_host != *expected).then(|| {
        let message = format!("Snapshot host {} does not match {expected}", snapshot.site_host);
        CrawlFailure::new(CrawlFailureCode::WrongPostingHost, message)
    })
}

fn reconciliation_failure(error: ReconciliationError) -> CrawlFailure {
    match error {
        ReconciliationError::SuspiciousEmptySnapshot => {
            CrawlFailure::new(CrawlFailureCode::SuspiciousSnapshot, "Empty snapshot rejected while open postings exist")
        }
        ReconciliationError::DuplicateExternalKey(key) => CrawlFailure::new(
            CrawlFailureCode::DuplicateExternalKey,
            format!("Snapshot contains duplicate external key {key}"),
        ),
        ReconciliationError::WrongCareerSite { expected, actual } => CrawlFailure::new(
            CrawlFailureCode::WrongSite,
            format!("Posting belongs to career site {}, expected {}", actual.value(), expected.value()),
        ),
        ReconciliationError::WrongPostingHost { expected, actual, external_key } => CrawlFailure::new(
            CrawlFailureCode::WrongPostingHost,
            format!("Posting {external_key} uses host {actual}, expected {expected}"),
        ),
    }
}

pub struct SelectDueSites {
    pub store: Arc<dyn CrawlStore>,
    pub clock: Arc<dyn Clock>,
    pub retry: RetryPolicy,
}

impl SelectDueSites {
    pub async fn execute(&self, limit: usize) -> Result<Vec<CareerSiteId>> {
        let now = self.clock.now();
        let mut due = Vec::new();
        for site in self.store.enabled_sites().await? {
            if due.len() == limit {
                break;
            }
            let history = self.store.latest_history(site.id).await?;
            if matches!(
                decide_crawl_eligibility(site.crawl_settings, history, &self.retry, now),
                CrawlEligibility::Due(_)
            ) {
                due.push(site.id);
            }
        }
        Ok(due)
    }
}
