use async_trait::async_trait;
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::identity::{CredentialId, UserId};
use finds_domain::posting::{JobPosting, JobPostingId, SkillDefinition};
use finds_domain::search::{CanonicalSkill, Filter};
use finds_domain::time::Instant;
use uuid::Uuid;

use super::UserSessionId;
use crate::Result;
use crate::audit::{AuditFilter, AuditRecord};
use crate::connection::{ConnectionPage, ConnectionRequest, PageResult};
use crate::crawl::{CrawlRunId, CrawlRunView, CrawlStatus, CrawlSummary};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillRequirementCounts {
    pub required: i64,
    pub preferred: i64,
    pub mentioned: i64,
}

/// Public discovery reads. Batched methods return one result per key in order, using one bounded
/// statement per batch; a page error stays local to its key.
#[async_trait]
pub trait DiscoveryQueries: Send + Sync {
    async fn site_by_slug(&self, slug: &str) -> Result<Option<CareerSite>>;

    async fn career_sites(&self, page: &ConnectionRequest) -> Result<PageResult<CareerSite>>;

    async fn skills(
        &self,
        query: Option<&str>,
        page: &ConnectionRequest,
    ) -> Result<PageResult<&'static SkillDefinition>>;

    async fn postings_by_id(&self, ids: &[JobPostingId]) -> Result<Vec<Option<JobPosting>>>;

    async fn sites_by_id(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CareerSite>>>;

    async fn posting_pages(&self, keys: &[(Filter, ConnectionRequest)]) -> Result<Vec<PageResult<JobPosting>>>;

    async fn skill_companies(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<CareerSite>>>;

    async fn related_skills(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<&'static SkillDefinition>>>;

    async fn requirement_counts(&self, skills: &[CanonicalSkill]) -> Result<Vec<SkillRequirementCounts>>;
}

/// `id` is a random management identity, never the WebAuthn credential ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedPasskey {
    pub id: Uuid,
    pub label: String,
    pub created_at: Instant,
    pub last_used_at: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: UserSessionId,
    pub created_at: Instant,
    pub expires_at: Instant,
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionPageKey {
    pub user_id: UserId,
    pub current_session_id: UserSessionId,
    pub now: Instant,
    pub page: ConnectionRequest,
}

#[async_trait]
pub trait AccountQueries: Send + Sync {
    async fn passkeys(&self, keys: &[(UserId, ConnectionRequest)]) -> Result<Vec<PageResult<ManagedPasskey>>>;

    async fn sessions(&self, keys: &[SessionPageKey]) -> Result<Vec<PageResult<SessionSummary>>>;

    async fn credential_id(&self, user_id: UserId, management_id: Uuid) -> Result<Option<CredentialId>>;
}

/// Operational reads. No provider failure text or infrastructure diagnostics enters these models.
#[async_trait]
pub trait OperationsQueries: Send + Sync {
    async fn crawl_summaries(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CrawlSummary>>>;

    async fn crawl_history(&self, keys: &[(CareerSiteId, ConnectionRequest)]) -> Result<Vec<PageResult<CrawlRunView>>>;

    async fn crawl_statuses(&self, pages: &[ConnectionRequest]) -> Result<Vec<PageResult<CrawlStatus>>>;

    async fn crawl_runs(&self, ids: &[CrawlRunId]) -> Result<Vec<Option<CrawlRunView>>>;

    async fn audit_pages(&self, keys: &[(AuditFilter, ConnectionRequest)]) -> Result<Vec<PageResult<AuditRecord>>>;

    async fn audit_events(&self, ids: &[Uuid]) -> Result<Vec<Option<AuditRecord>>>;
}

impl<T> ConnectionPage<T> {
    pub fn map<U>(self, node: impl Fn(T) -> U) -> ConnectionPage<U> {
        ConnectionPage {
            edges: self
                .edges
                .into_iter()
                .map(|edge| crate::connection::Edge { node: node(edge.node), cursor: edge.cursor })
                .collect(),
            has_next_page: self.has_next_page,
            has_previous_page: self.has_previous_page,
            total_count: self.total_count,
        }
    }
}
