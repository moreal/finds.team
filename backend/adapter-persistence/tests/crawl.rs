mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use finds_application::actor::{SessionPrincipal, UserActor};
use finds_application::command::{CommandMetadata, TraceIds};
use finds_application::connection::ConnectionRequest;
use finds_application::crawl::*;
use finds_application::ports::*;
use finds_application::testing::ManualClock;
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::crawl::*;
use finds_domain::identity::UserRole;
use finds_domain::posting::*;
use finds_domain::time::Instant;
use support::*;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn raw(key: &str, title: &str, description: &str) -> RawPosting {
    let url = PostingUrl::parse(&format!("https://jobs.example/{key}")).unwrap();
    RawPosting::new(key.into(), title.into(), description.into(), url).unwrap()
}

fn policy() -> ClosePolicy {
    ClosePolicy::new(2).unwrap()
}

async fn lease(database: &Database, site_id: CareerSiteId, acquired_at: Instant) -> CrawlLease {
    let mut tx = database.begin().await;
    let ttl = Duration::from_secs(300);
    assert!(tx.acquire_crawl_lease(site_id, "worker", acquired_at, ttl).await.unwrap());
    tx.commit().await.unwrap();
    CrawlLease { site_id, owner: "worker".into(), expires_at: acquired_at.saturating_add(ttl) }
}

async fn start(database: &Database, site_id: CareerSiteId, at: Instant) -> CrawlRunId {
    let mut tx = database.begin().await;
    let run_id = tx.start_crawl(site_id, at).await.unwrap();
    tx.commit().await.unwrap();
    run_id
}

/// Reconciles and applies a snapshot, twice to show that completion is idempotent.
async fn crawl(database: &Database, site: &CareerSite, postings: Vec<RawPosting>, at: Instant) -> CrawlChangeCounts {
    let store = &database.store;
    let lease = lease(database, site.id, at).await;
    let run_id = start(database, site.id, at).await;
    let fetched = postings.len();
    let snapshot = Snapshot {
        career_site_id: site.id,
        site_host: site.canonical_base_url.host().clone(),
        fetched_at: at,
        postings,
        source_revision: None,
    };
    let plan = reconcile(&store.site_postings(site.id).await.unwrap(), &snapshot, policy(), at).unwrap();
    let counts = store.complete_run(run_id, &lease, &plan, fetched, at).await.unwrap();
    assert_eq!(store.complete_run(run_id, &lease, &plan, fetched, at).await.unwrap(), counts);
    store.release_lease(&lease).await.unwrap();
    counts
}

async fn posting(database: &Database, site: &CareerSite, key: &str) -> JobPosting {
    let postings = database.store.site_postings(site.id).await.unwrap();
    postings.into_iter().find(|posting| posting.raw.external_key() == key).unwrap()
}

#[tokio::test]
async fn a_sync_plan_applies_every_kind_of_change() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let raws = |keys: &[&str]| keys.iter().map(|key| raw(key, "Title", "Kotlin")).collect::<Vec<_>>();
    crawl(&database, &site, raws(&["update", "touch", "missing", "close", "reopen"]), ago(50)).await;
    crawl(&database, &site, raws(&["update", "touch", "missing", "close"]), ago(40)).await;
    crawl(&database, &site, raws(&["update", "touch", "missing"]), ago(30)).await;
    let mut postings = raws(&["touch", "reopen", "insert"]);
    postings.push(raw("update", "New", "Rust"));
    let counts = crawl(&database, &site, postings, now()).await;
    let expected =
        CrawlChangeCounts { fetched: 4, inserted: 1, updated: 1, touched: 1, missing: 1, closed: 1, reopened: 1 };
    assert_eq!(counts, expected);

    let updated = posting(&database, &site, "update").await;
    assert_eq!((updated.raw.title(), updated.times().updated_at), ("New", now()));
    let touched = posting(&database, &site, "touch").await.times();
    assert_eq!((touched.updated_at, touched.last_seen_at), (ago(50), now()));
    assert_eq!(posting(&database, &site, "missing").await.consecutive_misses, 1);
    assert_eq!(posting(&database, &site, "close").await.times().closed_at, Some(now()));
    let reopened = posting(&database, &site, "reopen").await;
    assert_eq!((reopened.status(), reopened.consecutive_misses), (PostingStatus::Open, 0));
}

#[tokio::test]
async fn classification_follows_the_content_through_every_change() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let taxonomy = SkillTaxonomy::v1();
    let mut original = raw("a", "Backend Developer", "Requirements:\nKotlin required\nUnobtainium\nPreferred:\nJava");
    original.employment_hint = Some("정규직".into());
    original.location_hint = Some(" 서울 ".into());
    original.remote_hint = Some("hybrid".into());
    let mut updated = raw("a", "Backend Developer", "Preferred:\nRust");
    updated.employment_hint = Some("Other schedule".into());
    updated.location_hint = Some("  Moon   Base  ".into());
    let anchor = raw("anchor", "Anchor", "");
    for (seconds, postings, expected) in [
        (0, vec![original.clone()], &original),
        (1, vec![original.clone()], &original),
        (2, vec![updated.clone()], &updated),
        (3, vec![anchor.clone()], &updated),
        (4, vec![anchor.clone()], &updated),
        (5, vec![original.clone(), anchor.clone()], &original),
    ] {
        crawl(&database, &site, postings, after(seconds)).await;
        let stored = posting(&database, &site, "a").await;
        assert_eq!(stored.classification, Some(classify_posting(expected, taxonomy)), "{seconds}");
        assert_eq!(stored.status() == PostingStatus::Closed, seconds == 4);
    }
    let duplicate = "INSERT INTO posting_skills (job_posting_id, skill, canonical_slug, requirement_level)
                     SELECT id, 'other spelling', 'kotlin', 'PREFERRED' FROM job_postings WHERE external_key = 'a'";
    assert_eq!(database.rejects(duplicate).await, "23505");
}

#[tokio::test]
async fn an_unchanged_posting_gains_a_missing_classification() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let posting_text = raw("a", "Backend", "Kotlin required");
    crawl(&database, &site, vec![posting_text.clone()], now()).await;
    database.execute("DELETE FROM posting_skills").await;
    database
        .execute(
            "UPDATE job_postings SET taxonomy_version = NULL, role_category = NULL, employment_type = NULL,
               remote_policy = NULL, location_display_name = NULL, location_search_value = NULL",
        )
        .await;
    assert_eq!(posting(&database, &site, "a").await.classification, None);
    crawl(&database, &site, vec![posting_text.clone()], after(1)).await;
    let stored = posting(&database, &site, "a").await;
    assert_eq!(stored.classification, Some(classify_posting(&posting_text, SkillTaxonomy::v1())));
    assert_eq!((stored.times().updated_at, stored.times().last_seen_at), (now(), after(1)));
}

fn insertion(key: &str) -> SyncPlan {
    let raw = raw(key, "Title", "Text");
    let insert = vec![NewPosting { content_hash: raw.content_hash(), raw, observed_at: now() }];
    SyncPlan { insert, ..SyncPlan::default() }
}

#[tokio::test]
async fn completion_requires_its_own_unexpired_lease() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let other = database.site("other.example", "Other").await;
    let held = lease(&database, site.id, now()).await;
    let run_id = start(&database, site.id, now()).await;
    let complete = |lease: CrawlLease, at| {
        let store = database.store.clone();
        async move { store.complete_run(run_id, &lease, &insertion("a"), 1, at).await }
    };
    assert!(complete(held.clone(), held.expires_at).await.is_err());
    assert!(complete(CrawlLease { owner: "other".into(), ..held.clone() }, now()).await.is_err());
    let foreign = lease(&database, other.id, now()).await;
    assert!(complete(foreign, now()).await.is_err());
    database.store.release_lease(&CrawlLease { owner: "other".into(), ..held.clone() }).await.unwrap();
    assert_eq!(database.count("crawl_leases").await, 2);
    database.store.release_lease(&held).await.unwrap();
    assert!(complete(held.clone(), now()).await.is_err());
    assert_eq!(database.counts(["job_postings", "crawl_runs WHERE outcome IS NOT NULL"]).await, [0, 0]);

    let held = lease(&database, site.id, now()).await;
    let mut stale = insertion("a");
    let posting = PostingRef { id: JobPostingId::new(999).unwrap(), external_key: "gone".into() };
    stale.touch.push(PostingTouch { posting, observed_at: now() });
    assert!(database.store.complete_run(run_id, &held, &stale, 1, now()).await.is_err());
    assert_eq!(database.count("job_postings").await, 0, "earlier changes of the plan roll back");
    let (first, second) = tokio::join!(complete(held.clone(), now()), complete(held, now()));
    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(database.count("job_postings").await, 1);
}

#[tokio::test]
async fn runs_complete_once_and_successes_reset_the_failures() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let store = &database.store;
    assert_eq!(store.latest_history(site.id).await.unwrap(), None);
    let failure = CrawlFailure::new(CrawlFailureCode::RobotsDenied, "unreachable");
    for (seconds, failures) in [(1, 1), (2, 2)] {
        let run_id = start(&database, site.id, now()).await;
        store.fail_run(run_id, &failure, after(seconds)).await.unwrap();
        assert!(store.fail_run(run_id, &failure, after(seconds)).await.is_err());
        let history = CrawlHistory::new(CrawlOutcome::Failed, after(seconds), failures).unwrap();
        assert_eq!(store.latest_history(site.id).await.unwrap(), Some(history));
    }
    crawl(&database, &site, vec![], after(3)).await;
    let history = CrawlHistory::new(CrawlOutcome::Success, after(3), 0).unwrap();
    assert_eq!(store.latest_history(site.id).await.unwrap(), Some(history));
    let run_id = start(&database, site.id, after(4)).await;
    store.fail_run(run_id, &failure, after(4)).await.unwrap();
    assert_eq!(store.latest_history(site.id).await.unwrap().unwrap().consecutive_failures(), 1);
    assert_eq!(database.count("crawl_runs WHERE failure_message LIKE '%unreachable%'").await, 3);
}

#[tokio::test]
async fn a_lease_has_one_owner_until_it_expires() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    let mut contenders = Vec::new();
    for index in 0..8 {
        let mut tx = database.begin().await;
        contenders.push(tokio::spawn(async move {
            let owner = format!("worker-{index}");
            let won = tx.acquire_crawl_lease(site.id, &owner, now(), Duration::from_secs(60)).await.unwrap();
            tx.commit().await.unwrap();
            won
        }));
    }
    let mut winners = 0;
    for contender in contenders {
        winners += u32::from(contender.await.unwrap());
    }
    assert_eq!(winners, 1);
    for (seconds, acquired) in [(59, false), (60, true)] {
        let mut tx = database.begin().await;
        let ttl = Duration::from_secs(60);
        assert_eq!(tx.acquire_crawl_lease(site.id, "next", after(seconds), ttl).await.unwrap(), acquired);
    }
}

#[tokio::test]
async fn abandoned_runs_fail_in_batches_once_their_lease_expired() {
    let database = Database::new().await;
    let site = database.site("jobs.example", "Acme").await;
    start(&database, site.id, now()).await;
    let second = start(&database, site.id, now()).await;
    let held = lease(&database, site.id, now()).await;
    let store = &database.store;
    assert!(store.expire_abandoned_runs(now(), now(), 1001).await.is_err());
    assert_eq!(store.expire_abandoned_runs(after(299), now(), 10).await.unwrap(), 0);
    assert_eq!(store.expire_abandoned_runs(after(300), ago(1), 10).await.unwrap(), 0);
    assert_eq!(store.expire_abandoned_runs(after(300), now(), 1).await.unwrap(), 1);
    assert_eq!(store.expire_abandoned_runs(after(300), now(), 10).await.unwrap(), 1);
    assert_eq!(database.count("crawl_runs WHERE failure_code = 'LEASE_EXPIRED'").await, 2);
    assert!(store.complete_run(second, &held, &insertion("a"), 1, after(1)).await.is_err());
    assert_eq!(database.count("job_postings").await, 0);
}

/// Each fetch reports itself, then waits for its own permission to finish.
struct GatedSource {
    calls: AtomicUsize,
    started: Semaphore,
    gates: [Semaphore; 2],
}

#[async_trait]
impl SourceFetch for GatedSource {
    async fn fetch(&self, site: &CareerSite) -> Result<Snapshot, CrawlFailure> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.add_permits(1);
        self.gates[call].acquire().await.unwrap().forget();
        Ok(Snapshot {
            career_site_id: site.id,
            site_host: site.canonical_base_url.host().clone(),
            fetched_at: now(),
            postings: vec![raw("same", ["First", "Second"][call], "Text")],
            source_revision: None,
        })
    }
}

struct Fixture {
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    source: Arc<GatedSource>,
    crawl: Arc<CrawlSite>,
    command: CrawlSiteCommand,
}

const EFFECTS: [&str; 4] = ["crawl_runs", "command_requests", "audit_events", "crawl_leases"];

impl Fixture {
    async fn new() -> Self {
        let database = Arc::new(Database::new().await);
        let session = database.account(&["passkey"]).await;
        let site = database.site("jobs.example", "Acme").await;
        let clock = Arc::new(ManualClock::new(now()));
        let source = Arc::new(GatedSource {
            calls: AtomicUsize::new(0),
            started: Semaphore::new(0),
            gates: [Semaphore::new(0), Semaphore::new(0)],
        });
        let store = Arc::new(database.store.clone());
        let policy = CrawlPolicy {
            retry: RetryPolicy::new(vec![Duration::from_secs(300)]).unwrap(),
            close: policy(),
            lease_owner: "worker".into(),
            lease_ttl: Duration::from_secs(300),
        };
        let crawl = Arc::new(CrawlSite {
            store: store.clone(),
            source: source.clone(),
            clock: clock.clone(),
            transactions: store.clone(),
            security_events: store,
            policy: policy.validated().unwrap(),
            shutdown: CancellationToken::new(),
        });
        let roles = BTreeSet::from([UserRole::User, UserRole::Admin]);
        let principal = SessionPrincipal {
            actor: UserActor { user_id: USER, roles, authenticated_at: now() },
            session_id: session.id,
        };
        let command =
            CrawlSiteCommand { site_id: site.id, trigger: CrawlTrigger::Manual(principal), metadata: metadata() };
        Self { database, clock, source, crawl, command }
    }

    fn scheduled(&self) -> CrawlSiteCommand {
        CrawlSiteCommand { site_id: self.command.site_id, trigger: CrawlTrigger::Scheduled, metadata: metadata() }
    }

    fn spawn(&self, command: CrawlSiteCommand) -> tokio::task::JoinHandle<CrawlSiteResult> {
        let crawl = self.crawl.clone();
        tokio::spawn(async move { crawl.execute(&command).await.unwrap() })
    }

    async fn fetching(&self) {
        self.source.started.acquire().await.unwrap().forget();
    }
}

#[tokio::test]
async fn a_retry_during_the_fetch_returns_the_committed_run() {
    let f = Fixture::new().await;
    let original = f.spawn(f.command.clone());
    f.fetching().await;
    assert_eq!(f.database.counts(EFFECTS).await, [1; 4]);
    let replay = f.spawn(f.command.clone()).await.unwrap();
    assert!(matches!(replay, CrawlSiteResult::Triggered(_)));
    let changed = CrawlSiteCommand { site_id: site_id(999), ..f.command.clone() };
    assert_eq!(f.spawn(changed).await.unwrap(), CrawlSiteResult::IdempotencyConflict);
    f.source.gates[0].add_permits(1);
    assert_eq!(original.await.unwrap(), replay);
    assert_eq!(f.database.counts(EFFECTS).await, [1, 1, 1, 0]);
}

#[tokio::test]
async fn a_replaced_worker_can_neither_write_postings_nor_release_the_new_lease() {
    let f = Fixture::new().await;
    let first = f.spawn(f.command.clone());
    f.fetching().await;
    f.clock.set(after(301));
    let second = f.spawn(f.scheduled());
    f.fetching().await;
    f.source.gates[0].add_permits(1);
    let CrawlSiteResult::Triggered(run_id) = first.await.unwrap() else { panic!("not triggered") };
    let outcome = format!("crawl_runs WHERE id = {} AND outcome = 'FAILED'", run_id.value());
    assert_eq!(f.database.counts([&outcome, "crawl_leases", "job_postings"]).await, [1, 1, 0]);
    f.source.gates[1].add_permits(1);
    assert!(matches!(second.await.unwrap(), CrawlSiteResult::Succeeded(..)));
    assert_eq!(f.database.counts(["crawl_leases", "job_postings WHERE title = 'Second'"]).await, [0, 1]);
}

#[tokio::test]
async fn an_audit_failure_prevents_the_crawl_and_a_denial_is_recorded() {
    let f = Fixture::new().await;
    f.database.execute("ALTER TABLE audit_events ADD CONSTRAINT reject_fixture CHECK (false)").await;
    let result = f.crawl.execute(&f.command).await.unwrap();
    assert!(matches!(result, CrawlSiteResult::InfrastructureFailure(_)));
    assert_eq!(f.database.counts(EFFECTS).await, [0; 4]);
    assert_eq!(f.source.calls.load(Ordering::SeqCst), 0);

    f.database.execute("UPDATE user_sessions SET revoked_at = created_at").await;
    assert_eq!(f.crawl.execute(&f.command).await.unwrap(), CrawlSiteResult::Forbidden);
    let details = f.database.text("SELECT details::text FROM security_events").await;
    assert_eq!(details.as_deref(), Some(r#"{"reason": "FORBIDDEN"}"#));
    f.database.execute("ALTER TABLE security_events ADD CONSTRAINT reject_fixture CHECK (false) NOT VALID").await;
    assert!(f.crawl.execute(&f.command).await.is_err());
}

#[tokio::test]
async fn a_worker_lost_before_the_fetch_only_delays_the_next_window() {
    let f = Fixture::new().await;
    let lost = f.spawn(f.command.clone());
    f.fetching().await;
    lost.abort();
    assert!(lost.await.unwrap_err().is_cancelled());
    let CrawlSiteResult::Triggered(run_id) = f.crawl.execute(&f.command).await.unwrap() else { panic!("no replay") };
    let statuses = f.database.store.crawl_statuses(&[ConnectionRequest::new(None, None).unwrap()]).await.unwrap();
    let status = statuses[0].as_ref().unwrap().edges[0].node.clone();
    assert_eq!((status.run_id, status.outcome), (Some(run_id), None));
    assert_eq!(f.database.store.expire_abandoned_runs(after(300), now(), 10).await.unwrap(), 1);
    f.clock.set(after(900));
    f.source.gates[1].add_permits(1);
    let later = CrawlSiteCommand {
        metadata: CommandMetadata { trace: TraceIds::random(), idempotency_key: Uuid::from_u128(5) },
        ..f.scheduled()
    };
    assert!(matches!(f.crawl.execute(&later).await.unwrap(), CrawlSiteResult::Succeeded(..)));
    assert!(matches!(f.crawl.execute(&later).await.unwrap(), CrawlSiteResult::Triggered(_)));
    assert_eq!(f.source.calls.load(Ordering::SeqCst), 2);
}
