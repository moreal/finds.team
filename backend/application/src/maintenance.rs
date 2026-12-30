use std::sync::Arc;
use std::time::Duration;

use crate::Result;
use crate::ports::{Clock, Maintenance, Transactions};

const BATCH: u32 = 100;

/// Bounded cleanup steps, each safe to repeat and to run on several replicas.
pub struct RunMaintenance {
    pub store: Arc<dyn Maintenance>,
    pub transactions: Arc<dyn Transactions>,
    pub clock: Arc<dyn Clock>,
    pub crawl_lease_ttl: Duration,
}

impl RunMaintenance {
    pub async fn purge_expired_commands(&self) -> Result<u64> {
        self.store.purge_expired_commands(self.clock.now(), BATCH).await
    }

    pub async fn expire_abandoned_crawls(&self) -> Result<u64> {
        let now = self.clock.now();
        self.store.expire_abandoned_runs(now, now.saturating_sub(self.crawl_lease_ttl), BATCH).await
    }

    pub async fn purge_identity_ceremonies(&self) -> Result<u64> {
        let now = self.clock.now();
        let mut tx = self.transactions.begin().await?;
        let sessions = tx.purge_restricted_sessions(now, BATCH).await?;
        tx.purge_challenges(now, BATCH).await?;
        tx.commit().await?;
        Ok(sessions)
    }
}
