use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use finds_application::actor::{SessionPrincipal, UserActor};
use finds_application::audit::{AuditAction, AuditDetails, SecurityEventAction};
use finds_application::command::{CommandMetadata, CommandResourceId, TraceIds};
use finds_application::crawl::*;
use finds_application::ports::*;
use finds_application::registration::*;
use finds_application::testing::*;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::crawl::{ClosePolicy, CrawlHistory, CrawlOutcome, RetryPolicy, Snapshot};
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId, UserRole, UserStatus};
use finds_domain::posting::{JobPosting, JobPostingId, PostingTimes, PostingUrl, RawPosting};
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const USER: UserId = UserId(Uuid::from_u128(1));
const SESSION: UserSessionId = UserSessionId(Uuid::from_u128(11));

fn now() -> Instant {
    "2026-09-22T00:00:00Z".parse().unwrap()
}

fn ago(seconds: u64) -> Instant {
    now().saturating_sub(Duration::from_secs(seconds))
}

fn site_id(id: i64) -> CareerSiteId {
    CareerSiteId::new(id).unwrap()
}

fn site(id: i64, enabled: bool) -> CareerSite {
    let url = SiteUrl::parse(&format!("https://jobs{id}.example")).unwrap();
    let settings = CrawlSettings::new(CrawlSettings::default().successful_interval(), enabled).unwrap();
    CareerSite::new(site_id(id), url, SourceProvider::Greeting, "Acme".into(), settings, None).unwrap()
}

fn principal() -> SessionPrincipal {
    let roles = BTreeSet::from([UserRole::User, UserRole::Admin]);
    SessionPrincipal { actor: UserActor { user_id: USER, roles, authenticated_at: now() }, session_id: SESSION }
}

fn metadata() -> CommandMetadata {
    CommandMetadata { trace: TraceIds::random(), idempotency_key: Uuid::new_v4() }
}

async fn store(sites: Vec<CareerSite>) -> InMemoryStore {
    let store = InMemoryStore::default();
    store
        .edit(|state| {
            let email = EmailAddress::new("admin@example.test").unwrap();
            let credentials = [CredentialId::new("passkey").unwrap()];
            let roles = principal().actor.roles;
            state.users.insert(USER, User::restore(USER, email, UserStatus::Active, roles, credentials).unwrap());
            state.sessions.push(UserSession {
                id: SESSION,
                user_id: USER,
                created_at: now(),
                expires_at: now().saturating_add(Duration::from_secs(3600)),
                authenticated_at: now(),
                revoked_at: None,
            });
            state.sites = sites;
        })
        .await;
    store
}

async fn demote(store: &InMemoryStore) {
    store
        .edit(|state| {
            let demoted = state.users[&USER].revoke_role(UserRole::Admin).unwrap().unwrap();
            state.users.insert(USER, demoted);
        })
        .await;
}

async fn revoke(store: &InMemoryStore) {
    store.edit(|state| state.sessions[0].revoked_at = Some(now())).await;
}

/// Principals whose own claims are not enough, whatever the stored account says.
fn insufficient_principals() -> Vec<SessionPrincipal> {
    let changed = |change: fn(&mut SessionPrincipal)| {
        let mut principal = principal();
        change(&mut principal);
        principal
    };
    vec![
        changed(|principal| principal.actor.roles = [UserRole::User].into()),
        changed(|principal| principal.actor.authenticated_at = ago(301)),
        changed(|principal| principal.actor.authenticated_at = now().saturating_add(Duration::from_secs(1))),
        changed(|principal| principal.actor.user_id = UserId(Uuid::from_u128(9))),
        changed(|principal| principal.session_id = UserSessionId(Uuid::from_u128(9))),
    ]
}

struct FakeSource {
    store: InMemoryStore,
    result: Result<Snapshot, CrawlFailure>,
    hang: bool,
    fetches: AtomicUsize,
}

#[async_trait]
impl SourceFetch for FakeSource {
    async fn fetch(&self, _: &CareerSite) -> Result<Snapshot, CrawlFailure> {
        assert!(self.store.is_idle(), "source I/O ran inside a transaction");
        let state = self.store.state().await;
        assert_eq!(state.runs.len(), state.commands.len(), "the trigger commits before source I/O");
        self.fetches.fetch_add(1, Ordering::Relaxed);
        if self.hang {
            std::future::pending::<()>().await;
        }
        self.result.clone()
    }
}

struct Crawl {
    store: InMemoryStore,
    source: Arc<FakeSource>,
    events: Arc<RecordingSecurityEvents>,
    use_case: CrawlSite,
}

fn snapshot(keys: &[&str]) -> Snapshot {
    Snapshot {
        career_site_id: site_id(1),
        site_host: SiteHost::new("jobs1.example").unwrap(),
        fetched_at: now(),
        source_revision: None,
        postings: keys.iter().map(|key| raw(key)).collect(),
    }
}

fn raw(key: &str) -> RawPosting {
    let url = PostingUrl::parse(&format!("https://jobs1.example/postings/{key}")).unwrap();
    RawPosting::new(key.into(), format!("Title {key}"), "Description".into(), url).unwrap()
}

fn retry_policy() -> RetryPolicy {
    RetryPolicy::new([300, 1800, 7200].map(Duration::from_secs).to_vec()).unwrap()
}

impl Crawl {
    async fn new(sites: Vec<CareerSite>, result: Result<Snapshot, CrawlFailure>) -> Self {
        Self::with(sites, result, false, false).await
    }

    async fn with(
        sites: Vec<CareerSite>,
        result: Result<Snapshot, CrawlFailure>,
        hang: bool,
        events_unavailable: bool,
    ) -> Self {
        let store = store(sites).await;
        let source = Arc::new(FakeSource { store: store.clone(), result, hang, fetches: AtomicUsize::new(0) });
        let events = if events_unavailable {
            RecordingSecurityEvents::unavailable()
        } else {
            RecordingSecurityEvents::default()
        };
        let events = Arc::new(events);
        let policy = CrawlPolicy {
            retry: retry_policy(),
            close: ClosePolicy::new(2).unwrap(),
            lease_owner: "worker-1".into(),
            lease_ttl: Duration::from_secs(120),
        };
        let use_case = CrawlSite {
            store: Arc::new(store.clone()),
            source: source.clone(),
            clock: Arc::new(ManualClock::new(now())),
            transactions: Arc::new(store.clone()),
            security_events: events.clone(),
            policy: policy.validated().unwrap(),
            shutdown: CancellationToken::new(),
        };
        Self { store, source, events, use_case }
    }

    async fn run(&self, command: &CrawlSiteCommand) -> CrawlSiteResult {
        self.use_case.execute(command).await.unwrap()
    }

    fn fetches(&self) -> usize {
        self.source.fetches.load(Ordering::Relaxed)
    }
}

fn scheduled() -> CrawlSiteCommand {
    CrawlSiteCommand { site_id: site_id(1), trigger: CrawlTrigger::Scheduled, metadata: metadata() }
}

fn manual() -> CrawlSiteCommand {
    CrawlSiteCommand { trigger: CrawlTrigger::Manual(principal()), ..scheduled() }
}

#[tokio::test]
async fn a_crawl_that_cannot_start_leaves_no_trace() {
    let missing = Crawl::new(vec![], Ok(snapshot(&[]))).await;
    assert_eq!(missing.run(&scheduled()).await, CrawlSiteResult::NotFound);
    let disabled = Crawl::new(vec![site(1, false)], Ok(snapshot(&[]))).await;
    assert_eq!(disabled.run(&manual()).await, CrawlSiteResult::Disabled);
    let busy = Crawl::new(vec![site(1, true)], Ok(snapshot(&[]))).await;
    busy.store.edit(|state| state.leases.insert(site_id(1), "other".into())).await;
    assert_eq!(busy.run(&scheduled()).await, CrawlSiteResult::Busy);
    let recent = Crawl::new(vec![site(1, true)], Ok(snapshot(&[]))).await;
    let history = CrawlHistory::new(CrawlOutcome::Success, ago(3600), 0).unwrap();
    recent.store.edit(|state| state.histories.insert(site_id(1), history)).await;
    let next_eligible_at = now().saturating_add(Duration::from_secs(5 * 3600));
    assert_eq!(recent.run(&scheduled()).await, CrawlSiteResult::NotDue { next_eligible_at });
    for crawl in [&missing, &disabled, &busy, &recent] {
        let state = crawl.store.state().await;
        assert!(state.runs.is_empty() && state.commands.is_empty());
        assert_eq!(crawl.fetches(), 0);
    }
    assert!(matches!(recent.run(&manual()).await, CrawlSiteResult::Triggered(_)), "manual crawls ignore cadence");
}

#[tokio::test]
async fn a_manual_crawl_is_audited_and_replays_without_fetching_again() {
    let crawl = Crawl::new(vec![site(1, true), site(2, true)], Ok(snapshot(&["new"]))).await;
    let command = manual();
    let first = crawl.run(&command).await;
    let CrawlSiteResult::Triggered(run_id) = first else { panic!("{first:?}") };
    assert_eq!(crawl.run(&command).await, first);
    let changed = CrawlSiteCommand { site_id: site_id(2), ..command };
    assert_eq!(crawl.run(&changed).await, CrawlSiteResult::IdempotencyConflict);
    assert_eq!(crawl.fetches(), 1);
    let state = crawl.store.state().await;
    let [audit] = state.audit.as_slice() else { panic!("one audit event") };
    assert_eq!((audit.action, audit.target.kind), (AuditAction::ManualCrawlTriggered, "crawl_run"));
    assert_eq!(audit.target.id, run_id.value().to_string());
    let stored = state.commands.values().next().unwrap().result.as_ref().unwrap();
    assert_eq!(stored.resource_ids["crawl_run"], CommandResourceId::Number(run_id.value()));
    assert!(state.leases.is_empty());
}

#[tokio::test]
async fn manual_crawls_recheck_authorization_even_for_replays() {
    let mut principals = insufficient_principals();
    principals.extend([principal(), principal()]);
    let stored_changes = principals.len() - 2;
    for (index, denied) in principals.into_iter().enumerate() {
        let crawl = Crawl::new(vec![site(1, true)], Ok(snapshot(&[]))).await;
        let command = manual();
        crawl.run(&command).await;
        if index == stored_changes {
            demote(&crawl.store).await;
        } else if index > stored_changes {
            revoke(&crawl.store).await;
        }
        let command = CrawlSiteCommand { trigger: CrawlTrigger::Manual(denied), ..command };
        assert_eq!(crawl.run(&command).await, CrawlSiteResult::Forbidden, "{index}");
        let events = crawl.events.events();
        assert_eq!((events.len(), events[0].action), (1, SecurityEventAction::CrawlDenied));
        assert_eq!(events[0].career_site_id, Some(site_id(1)));
        assert_eq!(crawl.fetches(), 1);
    }
    let crawl = Crawl::with(vec![site(1, true)], Ok(snapshot(&[])), false, true).await;
    revoke(&crawl.store).await;
    assert!(crawl.use_case.execute(&manual()).await.is_err());
}

#[tokio::test]
async fn an_audit_failure_rolls_back_the_run_and_stays_retryable() {
    let crawl = Crawl::new(vec![site(1, true)], Ok(snapshot(&[]))).await;
    let command = manual();
    crawl.store.inject(Faults { audit: true, ..Faults::default() });
    assert!(matches!(crawl.run(&command).await, CrawlSiteResult::InfrastructureFailure(_)));
    let state = crawl.store.state().await;
    assert!(state.runs.is_empty() && state.commands.is_empty() && state.leases.is_empty());
    crawl.store.inject(Faults::default());
    assert!(matches!(crawl.run(&command).await, CrawlSiteResult::Triggered(_)));
}

#[tokio::test]
async fn a_successful_crawl_applies_its_plan() {
    let crawl = Crawl::new(vec![site(1, true)], Ok(snapshot(&["new"]))).await;
    let command = scheduled();
    let CrawlSiteResult::Succeeded(run_id, counts) = crawl.run(&command).await else { panic!("not successful") };
    assert_eq!(counts.fetched, 1);
    let state = crawl.store.state().await;
    let (plan, fetched) = state.runs[0].completed.as_ref().unwrap();
    assert_eq!((plan.insert.len(), *fetched), (1, 1));
    assert!(state.leases.is_empty() && state.audit.is_empty());
    assert!(state.commands.keys().all(|key| key.scope() == "SYSTEM:crawl_scheduler"));
    assert_eq!(crawl.run(&command).await, CrawlSiteResult::Triggered(run_id));
    assert!(matches!(crawl.run(&scheduled()).await, CrawlSiteResult::Succeeded(..)));
    assert_eq!(crawl.fetches(), 2);
}

#[tokio::test]
async fn failed_crawls_are_recorded_and_release_the_lease() {
    let denied = CrawlFailure::new(CrawlFailureCode::RobotsDenied, "/private denied");
    let foreign_site = Snapshot { career_site_id: site_id(2), ..snapshot(&[]) };
    let foreign_host = Snapshot { site_host: SiteHost::new("foreign.example").unwrap(), ..snapshot(&[]) };
    for (result, code) in [
        (Err(denied), CrawlFailureCode::RobotsDenied),
        (Ok(snapshot(&["dup", "dup"])), CrawlFailureCode::DuplicateExternalKey),
        (Ok(foreign_site), CrawlFailureCode::WrongSite),
        (Ok(foreign_host), CrawlFailureCode::WrongPostingHost),
        (Ok(snapshot(&[])), CrawlFailureCode::SuspiciousSnapshot),
    ] {
        let crawl = Crawl::new(vec![site(1, true)], result).await;
        if code == CrawlFailureCode::SuspiciousSnapshot {
            let raw = raw("existing");
            let times = PostingTimes {
                first_seen_at: ago(86_400),
                last_seen_at: ago(60),
                updated_at: ago(86_400),
                closed_at: None,
            };
            let id = JobPostingId::new(1).unwrap();
            let hash = raw.content_hash();
            let existing = JobPosting::new(id, site_id(1), raw, hash, 0, times, None).unwrap();
            crawl.store.edit(|state| state.postings.push(existing)).await;
        }
        let CrawlSiteResult::Failed(_, failure) = crawl.run(&scheduled()).await else { panic!("{code:?}") };
        assert_eq!(failure.code, code);
        let state = crawl.store.state().await;
        assert_eq!(state.runs[0].failure.as_ref(), Some(&failure));
        assert!(state.runs[0].completed.is_none() && state.leases.is_empty());
    }
}

#[tokio::test]
async fn a_persistence_failure_during_completion_is_reported_on_one_line() {
    let crawl = Crawl::new(vec![site(1, true)], Ok(snapshot(&["new"]))).await;
    crawl.store.inject(Faults { completion: true, ..Faults::default() });
    let result = crawl.run(&scheduled()).await;
    assert_eq!(result, CrawlSiteResult::InfrastructureFailure("database unavailable".into()));
    let state = crawl.store.state().await;
    assert_eq!(state.runs[0].failure.as_ref().unwrap().code, CrawlFailureCode::PersistenceFailed);
    assert!(state.leases.is_empty());
}

#[tokio::test]
async fn shutdown_cancels_the_fetch_and_a_manual_retry_replays() {
    let crawl = Crawl::with(vec![site(1, true)], Ok(snapshot(&[])), true, false).await;
    let command = manual();
    let cancel = async {
        tokio::task::yield_now().await;
        crawl.use_case.shutdown.cancel();
    };
    let (result, ()) = tokio::join!(crawl.run(&command), cancel);
    assert_eq!(crawl.run(&command).await, result);
    let state = crawl.store.state().await;
    assert_eq!(state.runs[0].failure.as_ref().unwrap().code, CrawlFailureCode::Cancelled);
    assert!(state.leases.is_empty() && state.runs.len() == 1);
}

#[tokio::test]
async fn due_sites_are_selected_in_order_and_limited_after_eligibility() {
    let store = store((1..=6).map(|id| site(id, id != 5)).collect()).await;
    store
        .edit(|state| {
            let history = |outcome, finished_at, failures| CrawlHistory::new(outcome, finished_at, failures).unwrap();
            state.histories.insert(site_id(2), history(CrawlOutcome::Success, ago(6 * 3600), 0));
            state.histories.insert(site_id(3), history(CrawlOutcome::Failed, ago(300), 1));
            state.histories.insert(site_id(4), history(CrawlOutcome::Success, ago(60), 0));
        })
        .await;
    let clock = Arc::new(ManualClock::new(now()));
    let select = SelectDueSites { store: Arc::new(store), clock, retry: retry_policy() };
    assert_eq!(select.execute(100).await.unwrap(), [1, 2, 3, 6].map(site_id));
    assert_eq!(select.execute(4).await.unwrap(), [1, 2, 3, 6].map(site_id));
    assert_eq!(select.execute(2).await.unwrap(), [1, 2].map(site_id));
}

#[derive(Clone, Copy, PartialEq)]
enum DuringDiscovery {
    Nothing,
    Demote,
    Revoke,
    RegisterHost,
}

struct FakeDiscovery {
    store: InMemoryStore,
    result: std::sync::Mutex<ProviderDiscovery>,
    during: DuringDiscovery,
    calls: AtomicUsize,
}

#[async_trait]
impl SourceDiscovery for FakeDiscovery {
    async fn detect(&self, _: &SiteUrl) -> ProviderDiscovery {
        self.calls.fetch_add(1, Ordering::Relaxed);
        match self.during {
            DuringDiscovery::Nothing => tokio::task::yield_now().await,
            DuringDiscovery::Demote => demote(&self.store).await,
            DuringDiscovery::Revoke => revoke(&self.store).await,
            DuringDiscovery::RegisterHost => self.store.edit(|state| state.sites.push(site(1, true))).await,
        }
        self.result.lock().unwrap().clone()
    }
}

struct Registration {
    store: InMemoryStore,
    discovery: Arc<FakeDiscovery>,
    events: Arc<RecordingSecurityEvents>,
    use_case: RegisterCareerSite,
}

impl Registration {
    async fn new(sites: Vec<CareerSite>, during: DuringDiscovery) -> Self {
        let store = store(sites).await;
        let detected = ProviderDiscovery::Detected(SourceProvider::Ninehire);
        let discovery = Arc::new(FakeDiscovery {
            store: store.clone(),
            result: detected.into(),
            during,
            calls: AtomicUsize::new(0),
        });
        let events = Arc::new(RecordingSecurityEvents::default());
        let use_case = RegisterCareerSite {
            transactions: Arc::new(store.clone()),
            discovery: discovery.clone(),
            clock: Arc::new(ManualClock::new(now())),
            security_events: events.clone(),
            default_crawl_settings: CrawlSettings::new(Duration::from_secs(12 * 3600), true).unwrap(),
        };
        Self { store, discovery, events, use_case }
    }

    async fn run(&self, command: &RegisterCareerSiteCommand) -> RegisterCareerSiteResult {
        self.use_case.execute(command).await.unwrap()
    }

    fn discoveries(&self) -> usize {
        self.discovery.calls.load(Ordering::Relaxed)
    }

    fn detect(&self, result: ProviderDiscovery) {
        *self.discovery.result.lock().unwrap() = result;
    }

    async fn assert_unchanged(&self) {
        let state = self.store.state().await;
        assert!(state.sites.is_empty() && state.commands.is_empty() && state.audit.is_empty());
    }
}

fn registration() -> RegisterCareerSiteCommand {
    RegisterCareerSiteCommand {
        url: "https://jobs1.example".into(),
        display_name: "Acme".into(),
        principal: principal(),
        metadata: metadata(),
    }
}

#[tokio::test]
async fn registration_requires_a_live_recent_administrator() {
    for denied in insufficient_principals() {
        let f = Registration::new(vec![], DuringDiscovery::Nothing).await;
        let command = RegisterCareerSiteCommand { principal: denied, ..registration() };
        assert_eq!(f.run(&command).await, RegisterCareerSiteResult::Forbidden);
        assert_eq!(f.discoveries(), 0);
        assert_eq!(f.events.events()[0].action, SecurityEventAction::RegistrationDenied);
        f.assert_unchanged().await;
    }
    for during in [DuringDiscovery::Demote, DuringDiscovery::Revoke] {
        let f = Registration::new(vec![], during).await;
        assert_eq!(f.run(&registration()).await, RegisterCareerSiteResult::Forbidden);
        assert_eq!(f.run(&registration()).await, RegisterCareerSiteResult::Forbidden);
        assert_eq!(f.discoveries(), 1);
        f.assert_unchanged().await;
    }
}

#[tokio::test]
async fn invalid_registrations_stop_before_discovery() {
    let f = Registration::new(vec![], DuringDiscovery::Nothing).await;
    let command = RegisterCareerSiteCommand { url: "http://jobs1.example".into(), ..registration() };
    assert!(matches!(f.run(&command).await, RegisterCareerSiteResult::InvalidUrl(_)));
    for name in [" ", " Acme "] {
        let command = RegisterCareerSiteCommand { display_name: name.into(), ..registration() };
        assert_eq!(f.run(&command).await, RegisterCareerSiteResult::InvalidDisplayName);
    }
    assert_eq!(f.discoveries(), 0);
}

#[tokio::test]
async fn registration_is_audited_and_replayed_by_normalized_url() {
    let f = Registration::new(vec![], DuringDiscovery::Nothing).await;
    let command = RegisterCareerSiteCommand { url: "HTTPS://JOBS1.EXAMPLE/path///".into(), ..registration() };
    f.store.inject(Faults { audit: true, ..Faults::default() });
    assert!(f.use_case.execute(&command).await.is_err());
    f.assert_unchanged().await;
    f.store.inject(Faults::default());

    let first = f.run(&command).await;
    let RegisterCareerSiteResult::Registered(site) = &first else { panic!("{first:?}") };
    assert_eq!(site.provider, SourceProvider::Ninehire);
    assert_eq!(site.crawl_settings.successful_interval(), Duration::from_secs(12 * 3600));
    let state = f.store.state().await;
    let [audit] = state.audit.as_slice() else { panic!("one audit event") };
    assert_eq!(audit.action, AuditAction::CareerSiteRegistered);
    assert_eq!(audit.details, AuditDetails::provider(SourceProvider::Ninehire));
    assert_eq!(audit.trace, command.metadata.trace);

    f.detect(ProviderDiscovery::Failed("offline".into()));
    let normalized = RegisterCareerSiteCommand { url: "https://jobs1.example/path".into(), ..command.clone() };
    assert_eq!(f.run(&normalized).await, first);
    let renamed = RegisterCareerSiteCommand { display_name: "Other".into(), ..command.clone() };
    assert_eq!(f.run(&renamed).await, RegisterCareerSiteResult::IdempotencyConflict);
    let moved = RegisterCareerSiteCommand { url: "https://other.example".into(), ..command };
    assert_eq!(f.run(&moved).await, RegisterCareerSiteResult::IdempotencyConflict);
    assert_eq!(f.store.state().await.audit.len(), 1);
}

#[tokio::test]
async fn existing_hosts_are_returned_without_an_audit_event() {
    let known = Registration::new(vec![site(1, true)], DuringDiscovery::Nothing).await;
    let command = registration();
    let expected = RegisterCareerSiteResult::AlreadyRegistered(site(1, true));
    assert_eq!(known.run(&command).await, expected);
    assert_eq!(known.run(&command).await, expected);
    assert_eq!(known.discoveries(), 0);
    let raced = Registration::new(vec![], DuringDiscovery::RegisterHost).await;
    assert_eq!(raced.run(&registration()).await, expected);
    assert!(known.store.state().await.audit.is_empty() && raced.store.state().await.audit.is_empty());
}

#[tokio::test]
async fn failed_discovery_can_be_retried_with_the_same_key() {
    let f = Registration::new(vec![], DuringDiscovery::Nothing).await;
    let command = registration();
    let providers = vec![SourceProvider::Flex, SourceProvider::Ninehire];
    for (discovery, expected) in [
        (ProviderDiscovery::Unsupported, RegisterCareerSiteResult::UnsupportedProvider),
        (ProviderDiscovery::Ambiguous(providers.clone()), RegisterCareerSiteResult::AmbiguousProvider(providers)),
        (ProviderDiscovery::Failed("down".into()), RegisterCareerSiteResult::DiscoveryFailed("down".into())),
    ] {
        f.detect(discovery);
        assert_eq!(f.run(&command).await, expected);
        f.assert_unchanged().await;
    }
    f.detect(ProviderDiscovery::Detected(SourceProvider::Flex));
    assert!(matches!(f.run(&command).await, RegisterCareerSiteResult::Registered(_)));
}

#[tokio::test]
async fn concurrent_registrations_with_one_key_share_one_result() {
    let f = Registration::new(vec![], DuringDiscovery::Nothing).await;
    let command = registration();
    let (left, right) = tokio::join!(f.run(&command), f.run(&command));
    assert!(matches!(left, RegisterCareerSiteResult::Registered(_)));
    assert_eq!(left, right);
    assert_eq!(f.discoveries(), 2);
    let state = f.store.state().await;
    assert_eq!((state.sites.len(), state.audit.len(), state.commands.len()), (1, 1, 1));
}
