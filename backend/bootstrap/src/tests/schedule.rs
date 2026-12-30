use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::support::*;
use crate::schedule::Schedule;

const SECOND: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn runs_never_overlap_and_survive_a_panic() {
    let schedule = Schedule { tasks: TaskTracker::new(), shutdown: CancellationToken::new() };
    let (running, started) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (now_running, now_started) = (running.clone(), started.clone());
    schedule.every(10 * SECOND, move || {
        let (running, started) = (now_running.clone(), now_started.clone());
        async move {
            assert_ne!(started.fetch_add(1, Ordering::SeqCst), 0, "the first run fails");
            assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0);
            tokio::time::sleep(25 * SECOND).await;
            running.fetch_sub(1, Ordering::SeqCst);
        }
    });
    tokio::time::sleep(9 * SECOND).await;
    assert_eq!(started.load(Ordering::SeqCst), 0);
    tokio::time::sleep(92 * SECOND).await;
    assert_eq!(started.load(Ordering::SeqCst), 5);
    schedule.shutdown.cancel();
    schedule.tasks.close();
    schedule.tasks.wait().await;
    assert_eq!(running.load(Ordering::SeqCst), 0);
}

/// `.invalid` never resolves, so each run fails without contacting anything.
async fn add_site(server: &Server, index: usize) {
    server
        .execute(format!(
            "INSERT INTO career_sites (canonical_base_url, host, provider, display_name, slug)
             VALUES ('https://jobs{index}.example.invalid/', 'jobs{index}.example.invalid', 'GREETING',
                     'Company {index}', 'company-{index}')"
        ))
        .await;
}

#[tokio::test]
async fn due_sites_are_crawled_once_and_a_failed_selection_shows_in_health() {
    let server = Server::with_settings(&["finds.crawl.scan-interval=300ms", "finds.crawl.dispatch-limit=2"]).await;
    let mut browser = Browser::without_session(&server);
    for index in 0..3 {
        add_site(&server, index).await;
    }
    wait_until(async || server.count("crawl_runs WHERE outcome = 'FAILED'").await == 3).await;
    tokio::time::sleep(SECOND).await;
    assert_eq!(server.count("crawl_runs").await, 3);

    server.execute("ALTER TABLE career_sites RENAME TO career_sites_gone").await;
    wait_until(async || browser.clone().get("/actuator/health").await.status == StatusCode::SERVICE_UNAVAILABLE).await;
    assert_eq!(browser.get("/actuator/health/liveness").await.status, StatusCode::OK);
    server.execute("ALTER TABLE career_sites_gone RENAME TO career_sites").await;
    wait_until(async || browser.clone().get("/actuator/health").await.status == StatusCode::OK).await;
}

async fn wait_until(condition: impl AsyncFn() -> bool) {
    for _ in 0..100 {
        if condition().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the condition was never met");
}
