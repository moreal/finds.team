use std::collections::HashMap;
use std::hash::Hash;
use std::iter::repeat;
use std::mem;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use finds_application::audit::{AuditFilter, AuditRecord};
use finds_application::connection::{ConnectionPage, ConnectionRequest, PageResult};
use finds_application::crawl::{CrawlRunId, CrawlRunView, CrawlStatus, CrawlSummary};
use finds_application::ports::{ManagedPasskey, SessionPageKey, SessionSummary, SkillRequirementCounts};
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::identity::UserId;
use finds_domain::posting::{JobPosting, JobPostingId, SkillDefinition};
use finds_domain::search::{CanonicalSkill, Filter};
use tokio::sync::oneshot;
use tokio::task::{unconstrained, yield_now};
use uuid::Uuid;

use crate::Services;
use crate::error::{Result, internal};

const MAX_BATCH_SIZE: usize = 100;

type BatchFuture<V> = Pin<Box<dyn Future<Output = finds_application::Result<Vec<V>>> + Send>>;
type Waiters<V> = Vec<oneshot::Sender<Result<V>>>;

/// Collects the keys requested while a query resolves and reads them with one port call.
pub struct Batch<K, V> {
    fetch: Box<dyn Fn(Vec<K>) -> BatchFuture<V> + Send + Sync>,
    pending: Mutex<HashMap<K, Waiters<V>>>,
}

impl<K: Clone + Eq + Hash, V: Clone> Batch<K, V> {
    fn new<P, F>(port: &Arc<P>, fetch: impl Fn(Arc<P>, Vec<K>) -> F + Send + Sync + 'static) -> Self
    where
        P: ?Sized + Send + Sync + 'static,
        F: Future<Output = finds_application::Result<Vec<V>>> + Send + 'static,
    {
        let port = port.clone();
        Self { fetch: Box::new(move |keys| Box::pin(fetch(port.clone(), keys))), pending: Mutex::default() }
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<K, Waiters<V>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enqueue(&self, key: K) -> (bool, oneshot::Receiver<Result<V>>) {
        let (sender, receiver) = oneshot::channel();
        let mut pending = self.pending();
        let opens_batch = pending.is_empty();
        pending.entry(key).or_default().push(sender);
        (opens_batch, receiver)
    }

    /// Tokio's cooperative budget would resume only 128 waiting fields at a time and so split the
    /// next batch, which is why waiting is unconstrained.
    pub async fn load(&self, key: K) -> Result<V> {
        let (opens_batch, value) = self.enqueue(key);
        if opens_batch {
            self.wait_until_no_field_adds_a_key().await;
            self.dispatch().await;
        }
        unconstrained(value).await.unwrap_or_else(|_| Err(internal("A batched read omitted a key")))
    }

    async fn wait_until_no_field_adds_a_key(&self) {
        let mut seen = 0;
        loop {
            let waiting = self.pending().len();
            if waiting == seen {
                return;
            }
            seen = waiting;
            yield_now().await;
        }
    }

    async fn dispatch(&self) {
        let (keys, waiters): (Vec<_>, Vec<_>) = mem::take(&mut *self.pending()).into_iter().unzip();
        let mut waiters = waiters.into_iter();
        for keys in keys.chunks(MAX_BATCH_SIZE) {
            let waiters: Vec<_> = waiters.by_ref().take(keys.len()).collect();
            let values = match (self.fetch)(keys.to_vec()).await {
                Ok(values) => values.into_iter().map(Ok).collect(),
                Err(error) => vec![Err(internal(error)); keys.len()],
            };
            for (waiter, value) in
                waiters.into_iter().zip(values).flat_map(|(all, value)| all.into_iter().zip(repeat(value)))
            {
                _ = waiter.send(value);
            }
        }
    }
}

impl<K: Clone + Eq + Hash, N: Clone> Batch<K, PageResult<N>> {
    pub async fn load_page(&self, key: K) -> Result<ConnectionPage<N>> {
        Ok(self.load(key).await??)
    }
}

type Pages<K, N> = Batch<K, PageResult<N>>;

pub struct Loaders {
    pub postings: Batch<JobPostingId, Option<JobPosting>>,
    pub sites: Batch<CareerSiteId, Option<CareerSite>>,
    pub posting_pages: Pages<(Filter, ConnectionRequest), JobPosting>,
    pub skill_companies: Pages<(CanonicalSkill, ConnectionRequest), CareerSite>,
    pub related_skills: Pages<(CanonicalSkill, ConnectionRequest), &'static SkillDefinition>,
    pub requirement_counts: Batch<CanonicalSkill, SkillRequirementCounts>,
    pub passkeys: Pages<(UserId, ConnectionRequest), ManagedPasskey>,
    pub sessions: Pages<SessionPageKey, SessionSummary>,
    pub crawl_summaries: Batch<CareerSiteId, Option<CrawlSummary>>,
    pub crawl_history: Pages<(CareerSiteId, ConnectionRequest), CrawlRunView>,
    pub crawl_statuses: Pages<ConnectionRequest, CrawlStatus>,
    pub crawl_runs: Batch<CrawlRunId, Option<CrawlRunView>>,
    pub audit_pages: Pages<(AuditFilter, ConnectionRequest), AuditRecord>,
    pub audit_events: Batch<Uuid, Option<AuditRecord>>,
}

impl Loaders {
    pub fn new(Services { discovery, accounts, operations, .. }: &Services) -> Self {
        Self {
            postings: Batch::new(discovery, |port, ids| async move { port.postings_by_id(&ids).await }),
            sites: Batch::new(discovery, |port, ids| async move { port.sites_by_id(&ids).await }),
            posting_pages: Batch::new(discovery, |port, keys| async move { port.posting_pages(&keys).await }),
            skill_companies: Batch::new(discovery, |port, keys| async move { port.skill_companies(&keys).await }),
            related_skills: Batch::new(discovery, |port, keys| async move { port.related_skills(&keys).await }),
            requirement_counts: Batch::new(discovery, |port, keys| async move { port.requirement_counts(&keys).await }),
            passkeys: Batch::new(accounts, |port, keys| async move { port.passkeys(&keys).await }),
            sessions: Batch::new(accounts, |port, keys| async move { port.sessions(&keys).await }),
            crawl_summaries: Batch::new(operations, |port, ids| async move { port.crawl_summaries(&ids).await }),
            crawl_history: Batch::new(operations, |port, keys| async move { port.crawl_history(&keys).await }),
            crawl_statuses: Batch::new(operations, |port, keys| async move { port.crawl_statuses(&keys).await }),
            crawl_runs: Batch::new(operations, |port, ids| async move { port.crawl_runs(&ids).await }),
            audit_pages: Batch::new(operations, |port, keys| async move { port.audit_pages(&keys).await }),
            audit_events: Batch::new(operations, |port, ids| async move { port.audit_events(&ids).await }),
        }
    }
}
