use finds_application::audit::AuditRecord;
use finds_application::crawl::{CrawlRunId, CrawlRunView};
use finds_application::operations::require_administrator;
use finds_domain::crawl::CrawlOutcome as Outcome;
use finds_domain::identity::UserRole as Role;
use necrassrs::{Id, Resolver};
use uuid::Uuid;

use crate::connection::{AuditEventConnection, CrawlStatusConnection, connection, page};
use crate::error::{ApiError, ErrorCode, Rejection, Result};
use crate::fields::{Args, Resolved};
use crate::filters::audit_filter;
use crate::generated::fields;
use crate::generated::types::{AuditAction, AuditActorKind, AuditOutcome, CrawlOutcome, SourceProvider, UserRole};
use crate::ids::NodeId;
use crate::scalars::DateTime;
use crate::{Query, RequestScope};

pub fn administrator(scope: &RequestScope) -> Result<()> {
    Ok(require_administrator(scope.principal.as_ref().map(|principal| &principal.actor))?)
}

fn failure(outcome: Option<Outcome>) -> Option<ApiError> {
    (outcome == Some(Outcome::Failed)).then(|| ApiError::new(ErrorCode::CrawlFailed, "Crawl failed"))
}

#[derive(Clone)]
pub struct CrawlChangeCounts {
    pub fetched: i32,
    pub inserted: i32,
    pub updated: i32,
    pub touched: i32,
    pub missing: i32,
    pub closed: i32,
    pub reopened: i32,
}

impl From<finds_application::crawl::CrawlChangeCounts> for CrawlChangeCounts {
    fn from(counts: finds_application::crawl::CrawlChangeCounts) -> Self {
        Self {
            fetched: counts.fetched,
            inserted: counts.inserted,
            updated: counts.updated,
            touched: counts.touched,
            missing: counts.missing,
            closed: counts.closed,
            reopened: counts.reopened,
        }
    }
}

#[derive(Clone)]
pub struct CrawlSummary {
    pub outcome: Option<CrawlOutcome>,
    pub finishedAt: Option<DateTime>,
}

impl From<finds_application::crawl::CrawlSummary> for CrawlSummary {
    fn from(summary: finds_application::crawl::CrawlSummary) -> Self {
        Self { outcome: summary.outcome.map(Into::into), finishedAt: summary.finished_at.map(Into::into) }
    }
}

#[derive(Clone)]
pub struct CrawlRun {
    pub id: Id,
    pub careerSiteId: Id,
    pub startedAt: DateTime,
    pub finishedAt: Option<DateTime>,
    pub outcome: Option<CrawlOutcome>,
    counts: CrawlChangeCounts,
    error: Option<ApiError>,
}

impl From<CrawlRunView> for CrawlRun {
    fn from(run: CrawlRunView) -> Self {
        Self {
            id: NodeId::CrawlRun(run.id).into(),
            careerSiteId: NodeId::CareerSite(run.site_id).into(),
            startedAt: run.started_at.into(),
            finishedAt: run.finished_at.map(Into::into),
            outcome: run.outcome.map(Into::into),
            counts: run.counts.into(),
            error: failure(run.outcome),
        }
    }
}

#[derive(Clone)]
pub struct CrawlStatus {
    pub careerSiteId: Id,
    pub runId: Option<Id>,
    pub outcome: Option<CrawlOutcome>,
    pub finishedAt: Option<DateTime>,
    error: Option<ApiError>,
}

impl From<finds_application::crawl::CrawlStatus> for CrawlStatus {
    fn from(status: finds_application::crawl::CrawlStatus) -> Self {
        Self {
            careerSiteId: NodeId::CareerSite(status.site_id).into(),
            runId: status.run_id.map(|id| NodeId::CrawlRun(id).into()),
            outcome: status.outcome.map(Into::into),
            finishedAt: status.finished_at.map(Into::into),
            error: failure(status.outcome),
        }
    }
}

#[derive(Clone)]
pub struct AuditDetails {
    pub role: Option<UserRole>,
    pub provider: Option<SourceProvider>,
    pub enabled: Option<bool>,
}

#[derive(Clone)]
pub struct AuditEvent {
    pub id: Id,
    pub occurredAt: DateTime,
    pub actorKind: AuditActorKind,
    pub actorUserId: Option<Id>,
    pub action: AuditAction,
    pub targetType: String,
    pub targetId: String,
    pub outcome: AuditOutcome,
    details: AuditDetails,
}

impl From<AuditRecord> for AuditEvent {
    fn from(record: AuditRecord) -> Self {
        let detail = |name: &str| record.details.fields().get(name).map(String::as_str);
        Self {
            id: NodeId::AuditEvent(record.id).into(),
            occurredAt: record.occurred_at.into(),
            actorKind: record.actor_kind.into(),
            actorUserId: record.actor_user_id.map(|id| NodeId::User(id).into()),
            action: record.action.into(),
            outcome: record.outcome.into(),
            details: AuditDetails {
                role: detail("role").and_then(Role::from_name).map(Into::into),
                provider: detail("provider").and_then(finds_domain::career::SourceProvider::from_name).map(Into::into),
                enabled: detail("enabled").map(|enabled| enabled == "true"),
            },
            targetType: record.target_type,
            targetId: record.target_id,
        }
    }
}

resolve_by_cloning! {
    CrawlRun { counts: CrawlChangeCounts, error: Option<ApiError> }
    CrawlStatus { error: Option<ApiError> }
    AuditEvent { details: AuditDetails }
}

pub async fn crawl_run(scope: &RequestScope, id: CrawlRunId) -> Result<CrawlRun> {
    administrator(scope)?;
    let run = scope.loaders.crawl_runs.load(id).await?;
    Ok(run.map(CrawlRun::from).ok_or(Rejection::NODE_UNAVAILABLE)?)
}

pub async fn audit_event(scope: &RequestScope, id: Uuid) -> Result<AuditEvent> {
    administrator(scope)?;
    let event = scope.loaders.audit_events.load(id).await?;
    Ok(event.map(AuditEvent::from).ok_or(Rejection::NODE_UNAVAILABLE)?)
}

impl Resolver<fields::Query::crawlStatuses, RequestScope> for Query {
    type Output = CrawlStatusConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::crawlStatuses>) -> Resolved<Self::Output> {
        administrator(scope)?;
        connection(async { scope.loaders.crawl_statuses.load_page(page(args.first, args.after)?).await }).await
    }
}

impl Resolver<fields::Query::auditEvents, RequestScope> for Query {
    type Output = AuditEventConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::auditEvents>) -> Resolved<Self::Output> {
        administrator(scope)?;
        connection(async {
            let key = (audit_filter(args.filter)?, page(args.first, args.after)?);
            scope.loaders.audit_pages.load_page(key).await
        })
        .await
    }
}
