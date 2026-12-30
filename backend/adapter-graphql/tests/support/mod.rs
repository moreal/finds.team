#![allow(dead_code)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_graphql::{GraphqlApi, GraphqlRequest, Services};
use async_trait::async_trait;
use finds_application::actor::{SessionPrincipal, UserActor};
use finds_application::audit::{AuditAction, AuditActorKind, AuditDetails, AuditFilter, AuditOutcome, AuditRecord};
use finds_application::connection::{ConnectionPage, ConnectionRequest, Cursor, Edge, PageResult};
use finds_application::crawl::*;
use finds_application::identity::{AdministratorAllowlist, Identity};
use finds_application::ports::*;
use finds_application::registration::RegisterCareerSite;
use finds_application::testing::*;
use finds_application::{Error, Result};
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::crawl::{ClosePolicy, CrawlOutcome, RetryPolicy, Snapshot};
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId, UserRole, UserStatus};
use finds_domain::posting::{
    JobPosting, JobPostingId, PostingTimes, PostingUrl, RawPosting, SkillDefinition, SkillTaxonomy, classify_posting,
};
use finds_domain::search::{CanonicalSkill, Filter};
use finds_domain::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const USER: UserId = UserId(Uuid::from_u128(1));
pub const SESSION: UserSessionId = UserSessionId(Uuid::from_u128(11));
pub const PASSKEY: Uuid = Uuid::from_u128(21);

pub fn now() -> Instant {
    "2026-09-22T00:00:00Z".parse().unwrap()
}

pub fn site_id(id: i64) -> CareerSiteId {
    CareerSiteId::new(id).unwrap()
}

pub fn site(id: i64) -> CareerSite {
    let url = SiteUrl::parse(&format!("https://jobs{id}.example")).unwrap();
    let slug = Some(format!("acme-{id}"));
    CareerSite::new(site_id(id), url, SourceProvider::Greeting, "Acme".into(), CrawlSettings::default(), slug).unwrap()
}

pub fn posting(id: i64, site: i64) -> JobPosting {
    let url = PostingUrl::parse(&format!("https://jobs{site}.example/{id}")).unwrap();
    let raw = RawPosting::new(id.to_string(), "Backend engineer".into(), "Requirements: Kotlin".into(), url).unwrap();
    let times = PostingTimes { first_seen_at: now(), last_seen_at: now(), updated_at: now(), closed_at: None };
    let classification = Some(classify_posting(&raw, SkillTaxonomy::v1()));
    let hash = raw.content_hash();
    JobPosting::new(JobPostingId::new(id).unwrap(), site_id(site), raw, hash, 0, times, classification).unwrap()
}

fn page<T>(nodes: Vec<T>) -> ConnectionPage<T> {
    let total_count = nodes.len() as i64;
    let edges = nodes.into_iter().enumerate().map(|(index, node)| Edge { node, cursor: Cursor(format!("c{index}")) });
    ConnectionPage { edges: edges.collect(), has_next_page: true, has_previous_page: false, total_count }
}

/// Fixed answers that record every port call and its keys.
#[derive(Default)]
pub struct StubReads {
    pub calls: Mutex<Vec<String>>,
    pub audit_filters: Mutex<Vec<AuditFilter>>,
    pub failing: AtomicBool,
}

impl StubReads {
    fn answer<K: std::fmt::Debug, V>(&self, call: &str, keys: &[K], value: impl Fn(&K) -> V) -> Result<Vec<V>> {
        self.calls.lock().unwrap().push(format!("{call}({})", keys.len()));
        if self.failing.load(Ordering::Relaxed) {
            return Err(Error::Infrastructure("database password=secret admin@example.test".into()));
        }
        Ok(keys.iter().map(value).collect())
    }
}

#[async_trait]
impl DiscoveryQueries for StubReads {
    async fn site_by_slug(&self, slug: &str) -> Result<Option<CareerSite>> {
        Ok((slug == "acme-1").then(|| site(1)))
    }

    async fn career_sites(&self, _: &ConnectionRequest) -> Result<PageResult<CareerSite>> {
        Ok(Ok(page(vec![site(1), site(2), site(3)])))
    }

    async fn skills(&self, query: Option<&str>, _: &ConnectionRequest) -> Result<PageResult<&'static SkillDefinition>> {
        let skills = SkillTaxonomy::v1().skills().iter();
        Ok(Ok(page(skills.filter(|skill| query.is_none_or(|query| skill.slug().contains(query))).collect())))
    }

    async fn postings_by_id(&self, ids: &[JobPostingId]) -> Result<Vec<Option<JobPosting>>> {
        self.answer("postings_by_id", ids, |id| (id.value() < 100).then(|| posting(id.value(), 1)))
    }

    async fn sites_by_id(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CareerSite>>> {
        self.answer("sites_by_id", ids, |id| (id.value() < 100).then(|| site(id.value())))
    }

    async fn posting_pages(&self, keys: &[(Filter, ConnectionRequest)]) -> Result<Vec<PageResult<JobPosting>>> {
        self.answer("posting_pages", keys, |(_, request)| {
            if request.after().is_some() {
                return Err(finds_application::connection::ConnectionError::InvalidCursor);
            }
            Ok(page(vec![posting(1, 1), posting(2, 1)]))
        })
    }

    async fn skill_companies(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<CareerSite>>> {
        self.answer("skill_companies", keys, |_| Ok(page(vec![site(1)])))
    }

    async fn related_skills(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<&'static SkillDefinition>>> {
        self.answer("related_skills", keys, |_| Ok(page(SkillTaxonomy::v1().skill("java").into_iter().collect())))
    }

    async fn requirement_counts(&self, skills: &[CanonicalSkill]) -> Result<Vec<SkillRequirementCounts>> {
        self.answer("requirement_counts", skills, |_| SkillRequirementCounts {
            required: 3,
            preferred: 2,
            mentioned: 1,
        })
    }
}

#[async_trait]
impl AccountQueries for StubReads {
    async fn passkeys(&self, keys: &[(UserId, ConnectionRequest)]) -> Result<Vec<PageResult<ManagedPasskey>>> {
        self.answer("passkeys", keys, |_| {
            Ok(page(vec![ManagedPasskey {
                id: PASSKEY,
                label: "Laptop".into(),
                created_at: now(),
                last_used_at: None,
            }]))
        })
    }

    async fn sessions(&self, keys: &[SessionPageKey]) -> Result<Vec<PageResult<SessionSummary>>> {
        self.answer("sessions", keys, |key| {
            let id = key.current_session_id;
            Ok(page(vec![SessionSummary { id, created_at: now(), expires_at: key.now, current: true }]))
        })
    }

    async fn credential_id(&self, user_id: UserId, management_id: Uuid) -> Result<Option<CredentialId>> {
        Ok((user_id == USER && management_id == PASSKEY).then(|| CredentialId::new("passkey").unwrap()))
    }
}

fn run(id: CrawlRunId) -> CrawlRunView {
    CrawlRunView {
        id,
        site_id: site_id(1),
        started_at: now(),
        finished_at: Some(now()),
        outcome: Some(CrawlOutcome::Failed),
        counts: CrawlChangeCounts::default(),
    }
}

#[async_trait]
impl OperationsQueries for StubReads {
    async fn crawl_summaries(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CrawlSummary>>> {
        self.answer("crawl_summaries", ids, |id| {
            (id.value() == 1).then(|| CrawlSummary { outcome: Some(CrawlOutcome::Success), finished_at: Some(now()) })
        })
    }

    async fn crawl_history(&self, keys: &[(CareerSiteId, ConnectionRequest)]) -> Result<Vec<PageResult<CrawlRunView>>> {
        self.answer("crawl_history", keys, |_| Ok(page(vec![run(CrawlRunId::new(9).unwrap())])))
    }

    async fn crawl_statuses(&self, pages: &[ConnectionRequest]) -> Result<Vec<PageResult<CrawlStatus>>> {
        self.answer("crawl_statuses", pages, |_| {
            let run_id = Some(CrawlRunId::new(9).unwrap());
            let outcome = Some(CrawlOutcome::Success);
            Ok(page(vec![
                CrawlStatus { site_id: site_id(7), run_id, outcome, finished_at: Some(Instant::from_epoch_seconds(0)) },
                CrawlStatus { site_id: site_id(8), run_id: None, outcome: None, finished_at: None },
            ]))
        })
    }

    async fn crawl_runs(&self, ids: &[CrawlRunId]) -> Result<Vec<Option<CrawlRunView>>> {
        self.answer("crawl_runs", ids, |id| (id.value() < 100).then(|| run(*id)))
    }

    async fn audit_pages(&self, keys: &[(AuditFilter, ConnectionRequest)]) -> Result<Vec<PageResult<AuditRecord>>> {
        self.audit_filters.lock().unwrap().extend(keys.iter().map(|(filter, _)| filter.clone()));
        self.answer("audit_pages", keys, |_| Ok(page(vec![record(Uuid::from_u128(5))])))
    }

    async fn audit_events(&self, ids: &[Uuid]) -> Result<Vec<Option<AuditRecord>>> {
        self.answer("audit_events", ids, |id| (*id == Uuid::from_u128(5)).then(|| record(*id)))
    }
}

fn record(id: Uuid) -> AuditRecord {
    AuditRecord {
        id,
        occurred_at: now(),
        actor_kind: AuditActorKind::User,
        actor_user_id: Some(USER),
        action: AuditAction::CareerSiteRegistered,
        target_type: "career_site".into(),
        target_id: "1".into(),
        outcome: AuditOutcome::Succeeded,
        details: AuditDetails::provider(SourceProvider::Greeting),
    }
}

struct StubSource;

#[async_trait]
impl SourceDiscovery for StubSource {
    async fn detect(&self, url: &SiteUrl) -> ProviderDiscovery {
        match url.host().as_str() {
            "greeting.example" => ProviderDiscovery::Detected(SourceProvider::Greeting),
            "broken.example" => ProviderDiscovery::Failed("internal host 10.0.0.1".into()),
            "both.example" => ProviderDiscovery::Ambiguous(vec![SourceProvider::Ninehire, SourceProvider::Flex]),
            _ => ProviderDiscovery::Unsupported,
        }
    }
}

#[async_trait]
impl SourceFetch for StubSource {
    async fn fetch(&self, _: &CareerSite) -> std::result::Result<Snapshot, CrawlFailure> {
        Err(CrawlFailure::new(CrawlFailureCode::RobotsDenied, "secret provider detail"))
    }
}

pub struct Harness {
    pub store: InMemoryStore,
    pub reads: Arc<StubReads>,
    pub events: Arc<RecordingSecurityEvents>,
}

impl Harness {
    pub fn new() -> Self {
        Self { store: InMemoryStore::default(), reads: Arc::default(), events: Arc::default() }
    }

    /// Stores one site and an administrator with one Passkey and one session.
    pub async fn seeded() -> Self {
        let harness = Self::new();
        let seed = |state: &mut State| {
            let email = EmailAddress::new("admin@example.test").unwrap();
            let credentials = [CredentialId::new("passkey").unwrap()];
            let user = User::restore(USER, email, UserStatus::Active, principal().actor.roles, credentials).unwrap();
            state.users.insert(USER, user);
            state.sessions.push(UserSession {
                id: SESSION,
                user_id: USER,
                created_at: now(),
                expires_at: now().saturating_add(Duration::from_secs(3600)),
                authenticated_at: now(),
                revoked_at: None,
            });
            state.sites.push(site(1));
        };
        harness.store.edit(seed).await;
        harness
    }

    pub fn api(&self) -> GraphqlApi {
        let store = Arc::new(self.store.clone());
        let clock = Arc::new(ManualClock::new(now()));
        GraphqlApi::new(Services {
            discovery: self.reads.clone(),
            accounts: self.reads.clone(),
            operations: self.reads.clone(),
            identity: Arc::new(Identity {
                transactions: store.clone(),
                clock: clock.clone(),
                random: Arc::new(PredictableRandom::default()),
                hashes: Arc::new(PublicKeyHashes::default()),
                notifier: Arc::new(InMemoryNotifier::default()),
                initial_roles: Arc::new(AdministratorAllowlist::new([])),
            }),
            register: Arc::new(RegisterCareerSite {
                transactions: store.clone(),
                discovery: Arc::new(StubSource),
                clock: clock.clone(),
                security_events: self.events.clone(),
                default_crawl_settings: CrawlSettings::default(),
            }),
            crawl: Arc::new(CrawlSite {
                store: store.clone(),
                source: Arc::new(StubSource),
                clock: clock.clone(),
                transactions: store,
                security_events: self.events.clone(),
                policy: CrawlPolicy {
                    retry: RetryPolicy::new(vec![Duration::from_secs(300)]).unwrap(),
                    close: ClosePolicy::new(2).unwrap(),
                    lease_owner: "test".into(),
                    lease_ttl: Duration::from_secs(600),
                },
                shutdown: CancellationToken::new(),
            }),
            security_events: self.events.clone(),
            clock,
        })
    }

    pub async fn execute(&self, query: &str, principal: Option<SessionPrincipal>) -> serde_json::Value {
        self.execute_request(GraphqlRequest { query: query.into(), ..Default::default() }, principal).await
    }

    pub async fn execute_request(
        &self,
        request: GraphqlRequest,
        principal: Option<SessionPrincipal>,
    ) -> serde_json::Value {
        self.api().execute(request, principal).await
    }
}

pub fn principal() -> SessionPrincipal {
    let roles = BTreeSet::from([UserRole::User, UserRole::Admin]);
    SessionPrincipal { actor: UserActor { user_id: USER, roles, authenticated_at: now() }, session_id: SESSION }
}

pub fn ordinary_principal() -> SessionPrincipal {
    let mut principal = principal();
    principal.actor.roles = BTreeSet::from([UserRole::User]);
    principal
}
