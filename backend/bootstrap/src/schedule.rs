use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use finds_application::command::{CommandMetadata, TraceIds};
use finds_application::crawl::{CrawlSite, CrawlSiteCommand, CrawlSiteResult, CrawlTrigger, SelectDueSites};
use finds_application::ports::Clock;
use finds_domain::career::CareerSiteId;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::name_uuid;

pub struct Schedule {
    pub tasks: TaskTracker,
    pub shutdown: CancellationToken,
}

impl Schedule {
    pub fn every<F>(&self, interval: Duration, job: impl Fn() -> F + Send + 'static)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let shutdown = self.shutdown.clone();
        let mut ticks = interval_at(Instant::now() + interval, interval);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.tasks.spawn(async move {
            while shutdown.run_until_cancelled(ticks.tick()).await.is_some() {
                if tokio::spawn(job()).await.is_err() {
                    tracing::error!("A scheduled job panicked");
                }
            }
        });
    }
}

pub struct CrawlScheduler {
    select: SelectDueSites,
    crawl: Arc<CrawlSite>,
    clock: Arc<dyn Clock>,
    limit: usize,
    interval: Duration,
    permits: Arc<Semaphore>,
    last_selection_succeeded: AtomicBool,
}

impl CrawlScheduler {
    pub fn new(
        select: SelectDueSites,
        crawl: Arc<CrawlSite>,
        limit: usize,
        concurrency: usize,
        interval: Duration,
    ) -> Self {
        Self {
            clock: select.clock.clone(),
            select,
            crawl,
            limit,
            interval,
            permits: Arc::new(Semaphore::new(concurrency)),
            last_selection_succeeded: AtomicBool::new(true),
        }
    }

    pub fn is_healthy(&self) -> bool {
        self.last_selection_succeeded.load(Ordering::Relaxed)
    }

    pub async fn scan(&self) {
        let window = self.clock.now().epoch_millis().div_euclid(self.interval.as_millis() as i64);
        let due = self.select.execute(self.limit).await;
        self.last_selection_succeeded.store(due.is_ok(), Ordering::Relaxed);
        let due = match due {
            Ok(due) => due,
            Err(error) => return tracing::error!(%error, "Scheduled crawl selection failed"),
        };
        let mut runs = JoinSet::new();
        for site_id in due {
            let (crawl, permits) = (self.crawl.clone(), self.permits.clone());
            let command = self.command_shared_by_replicas(site_id, window);
            runs.spawn(async move {
                let _permit = permits.acquire_owned().await;
                if !crawl.shutdown.is_cancelled() {
                    run(&crawl, command).await;
                }
            });
        }
        while let Some(run) = runs.join_next().await {
            if run.is_err() {
                tracing::error!("Scheduled crawl panicked");
            }
        }
    }

    fn command_shared_by_replicas(&self, site_id: CareerSiteId, window: i64) -> CrawlSiteCommand {
        let key = format!("crawl_scheduler:{}:{}:{window}", site_id.value(), self.interval.as_millis());
        let metadata = CommandMetadata { trace: TraceIds::random(), idempotency_key: name_uuid(&key) };
        CrawlSiteCommand { site_id, trigger: CrawlTrigger::Scheduled, metadata }
    }
}

async fn run(crawl: &CrawlSite, command: CrawlSiteCommand) {
    let career_site_id = command.site_id.value();
    match crawl.execute(&command).await {
        Ok(result) => tracing::info!(%career_site_id, outcome = outcome(&result), "Scheduled crawl finished"),
        Err(error) => tracing::error!(%career_site_id, %error, "Scheduled crawl failed unexpectedly"),
    }
}

fn outcome(result: &CrawlSiteResult) -> &'static str {
    match result {
        CrawlSiteResult::Succeeded(..) => "succeeded",
        CrawlSiteResult::Failed(..) => "failed",
        CrawlSiteResult::NotFound => "not_found",
        CrawlSiteResult::NotDue { .. } => "not_due",
        CrawlSiteResult::Disabled => "disabled",
        CrawlSiteResult::Busy => "busy",
        CrawlSiteResult::InfrastructureFailure(_) => "infrastructure_failure",
        CrawlSiteResult::Triggered(_) => "replayed",
        CrawlSiteResult::Forbidden => "forbidden",
        CrawlSiteResult::IdempotencyConflict => "idempotency_conflict",
    }
}
