use std::time::Duration;

use finds_domain::career::{CareerSiteId, CrawlSettings};
use finds_domain::crawl::*;
use finds_domain::posting::*;
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;

fn now() -> Instant {
    "2026-09-22T00:00:00Z".parse().unwrap()
}

fn minutes(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

fn retry_policy() -> RetryPolicy {
    RetryPolicy::new(vec![minutes(5), minutes(30), minutes(120)]).unwrap()
}

fn decide(history: Option<CrawlHistory>, now: Instant) -> CrawlEligibility {
    decide_crawl_eligibility(CrawlSettings::default(), history, &retry_policy(), now)
}

#[test]
fn eligibility_follows_history() {
    assert_eq!(decide(None, now()), CrawlEligibility::Due(CrawlDueReason::NeverCrawled));

    let finished_at = now().saturating_sub(minutes(1));
    let next_eligible_at = finished_at.saturating_add(minutes(360));
    let success = CrawlHistory::new(CrawlOutcome::Success, finished_at, 0).ok();
    assert_eq!(decide(success, now()), CrawlEligibility::NotDue { next_eligible_at });
    assert_eq!(decide(success, next_eligible_at), CrawlEligibility::Due(CrawlDueReason::SuccessIntervalElapsed));

    let repeated = CrawlHistory::new(CrawlOutcome::Failed, now().saturating_sub(minutes(60)), 99).ok();
    let bounded = CrawlEligibility::NotDue { next_eligible_at: now().saturating_add(minutes(60)) };
    assert_eq!(decide(repeated, now()), bounded);

    let first = CrawlHistory::new(CrawlOutcome::Failed, now().saturating_sub(minutes(5)), 1).ok();
    assert_eq!(decide(first, now()), CrawlEligibility::Due(CrawlDueReason::RetryBackoffElapsed));

    let disabled = CrawlSettings::new(minutes(360), false).unwrap();
    assert_eq!(decide_crawl_eligibility(disabled, None, &retry_policy(), now()), CrawlEligibility::Disabled);

    let distant = CrawlHistory::new(CrawlOutcome::Success, Instant::MAX.saturating_sub(Duration::from_secs(1)), 0).ok();
    assert_eq!(
        decide(distant, Instant::MAX.saturating_sub(Duration::from_nanos(1))),
        CrawlEligibility::NotDue { next_eligible_at: Instant::MAX }
    );
}

#[test]
fn retry_policy_history_and_close_policy_reject_inconsistent_values() {
    assert!(RetryPolicy::new(vec![]).is_err());
    assert!(RetryPolicy::new(vec![minutes(5), minutes(1)]).is_err());
    assert!(RetryPolicy::new(vec![Duration::ZERO]).is_err());
    assert!(CrawlHistory::new(CrawlOutcome::Failed, now(), 0).is_err());
    assert!(CrawlHistory::new(CrawlOutcome::Success, now(), 1).is_err());
    assert!(ClosePolicy::new(0).is_err());
}

fn site(id: i64) -> CareerSiteId {
    CareerSiteId::new(id).unwrap()
}

fn raw_at(host: &str, key: &str, description: &str) -> RawPosting {
    let url = PostingUrl::parse(&format!("https://{host}/postings/{key}")).unwrap();
    RawPosting::new(key.into(), format!("Title {key}"), description.into(), url).unwrap()
}

fn raw(key: &str) -> RawPosting {
    raw_at("jobs.example", key, "Description")
}

fn snapshot(postings: Vec<RawPosting>) -> Snapshot {
    Snapshot {
        career_site_id: site(1),
        site_host: SiteHost::new("jobs.example").unwrap(),
        fetched_at: now(),
        postings,
        source_revision: None,
    }
}

fn persisted(raw: RawPosting, misses: u32, closed: bool) -> JobPosting {
    let first_seen_at = now().saturating_sub(minutes(1440));
    let times = PostingTimes {
        first_seen_at,
        last_seen_at: first_seen_at,
        updated_at: first_seen_at,
        closed_at: closed.then_some(first_seen_at),
    };
    let hash = raw.content_hash();
    JobPosting::new(JobPostingId::new(1).unwrap(), site(1), raw, hash, misses, times, None).unwrap()
}

fn open(key: &str, misses: u32) -> JobPosting {
    persisted(raw(key), misses, false)
}

fn plan(existing: &[JobPosting], observed: Vec<RawPosting>) -> SyncPlan {
    reconcile(existing, &snapshot(observed), ClosePolicy::new(2).unwrap(), now()).unwrap()
}

#[test]
fn observed_postings_are_inserted_touched_updated_or_reopened() {
    let changed = persisted(raw_at("jobs.example", "changed", "Old"), 1, false);
    let existing = [open("same", 1), changed, persisted(raw("back"), 2, true)];
    let result = plan(&existing, vec![raw("same"), raw("new"), raw("changed"), raw("back"), raw("a-new")]);
    let inserted: Vec<_> = result.insert.iter().map(|insert| insert.raw.external_key()).collect();
    assert_eq!(inserted, ["a-new", "new"]);
    assert_eq!(result.touch[0].posting.external_key, "same");
    assert_eq!(result.update[0].raw.description_text, "Description");
    assert_eq!(result.update[0].observed_at, now());
    assert_eq!(result.reopen[0].posting.external_key, "back");
    assert_eq!(result.operation_count(), 5);
}

#[test]
fn absent_postings_are_missed_then_closed() {
    let first = plan(&[open("gone", 0), open("present", 0)], vec![raw("present")]);
    assert_eq!((first.mark_missing[0].consecutive_misses, first.close.len()), (1, 0));
    let second = plan(&[open("gone", 1), open("present", 0)], vec![raw("present")]);
    assert_eq!((second.close[0].consecutive_misses, second.close[0].closed_at), (2, now()));
    let saturated = plan(&[open("gone", i32::MAX as u32), open("present", 0)], vec![raw("present")]);
    assert_eq!(saturated.close[0].consecutive_misses, i32::MAX as u32);
    assert!(plan(&[persisted(raw("closed"), 2, true)], vec![]).is_empty());
}

#[test]
fn inconsistent_snapshots_are_rejected() {
    let policy = ClosePolicy::new(2).unwrap();
    assert_eq!(
        reconcile(&[], &snapshot(vec![raw("one"), raw("dup"), raw("dup")]), policy, now()),
        Err(ReconciliationError::DuplicateExternalKey("dup".into()))
    );
    assert_eq!(
        reconcile(&[open("existing", 0)], &snapshot(vec![]), policy, now()),
        Err(ReconciliationError::SuspiciousEmptySnapshot)
    );
    let mut other = open("other", 0);
    other.career_site_id = site(2);
    assert_eq!(
        reconcile(&[other], &snapshot(vec![raw("other")]), policy, now()),
        Err(ReconciliationError::WrongCareerSite { expected: site(1), actual: site(2) })
    );
    assert_eq!(
        reconcile(&[], &snapshot(vec![raw_at("foreign.example", "foreign", "")]), policy, now()),
        Err(ReconciliationError::WrongPostingHost {
            expected: SiteHost::new("jobs.example").unwrap(),
            actual: SiteHost::new("foreign.example").unwrap(),
            external_key: "foreign".into(),
        })
    );
}
