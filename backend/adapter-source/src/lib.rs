//! Discovers and crawls career sites over the public internet.

mod config;
mod fetcher;
mod fingerprint;
mod flex;
mod greeting;
mod html;
mod network;
mod ninehire;
mod robots;
mod sitemap;
#[cfg(test)]
mod testing;
mod web;

use std::sync::Arc;

use async_trait::async_trait;
use finds_application::crawl::{CrawlFailure, CrawlFailureCode};
use finds_application::ports::{Clock, ProviderDiscovery, SourceDiscovery, SourceFetch};
use finds_domain::career::{CareerSite, SiteUrl, SourceProvider};
use finds_domain::crawl::Snapshot;

pub use config::SourceConfig;
use fetcher::Fetcher;
use network::{Internet, Network, trusted_roots};

/// Every supported career-site provider behind one polite, SSRF-safe HTTP client. Clones share the
/// robots.txt cache and the per-host request spacing.
#[derive(Clone)]
pub struct Sources {
    fetcher: Arc<Fetcher>,
    clock: Arc<dyn Clock>,
}

impl Sources {
    /// Fails when a setting is out of bounds or the system provides no trusted root certificates.
    pub fn new(config: SourceConfig, clock: Arc<dyn Clock>) -> finds_application::Result<Self> {
        config.validate()?;
        let internet = Internet::new(&config, trusted_roots()?)?;
        Ok(Self::over(Arc::new(internet), config, clock))
    }

    fn over(network: Arc<dyn Network>, config: SourceConfig, clock: Arc<dyn Clock>) -> Self {
        Self { fetcher: Arc::new(Fetcher::new(network, config)), clock }
    }
}

#[async_trait]
impl SourceDiscovery for Sources {
    async fn detect(&self, url: &SiteUrl) -> ProviderDiscovery {
        fingerprint::detect(&self.fetcher, url).await
    }
}

#[async_trait]
impl SourceFetch for Sources {
    async fn fetch(&self, site: &CareerSite) -> Result<Snapshot, CrawlFailure> {
        let crawl = async {
            match site.provider {
                SourceProvider::Flex => flex::crawl(&self.fetcher, site).await,
                SourceProvider::Greeting => greeting::crawl(&self.fetcher, site).await,
                SourceProvider::Ninehire => ninehire::crawl(&self.fetcher, site).await,
            }
        };
        let postings = tokio::time::timeout(self.fetcher.config.site_timeout, crawl)
            .await
            .map_err(|_| CrawlFailure::new(CrawlFailureCode::Timeout, "Site crawl timed out"))??;
        Ok(Snapshot {
            career_site_id: site.id,
            site_host: site.canonical_base_url.host().clone(),
            fetched_at: self.clock.now(),
            postings,
            source_revision: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::{Script, ok, site, sources};

    #[tokio::test(start_paused = true)]
    async fn a_crawl_that_exceeds_the_site_timeout_fails() {
        let script = Script::new([("https://acme.careers.team/robots.txt", ok(""))]);
        script.set_latency(Duration::from_secs(61));
        let failure = sources(&script).fetch(&site("https://acme.careers.team", SourceProvider::Flex)).await;
        assert_eq!(failure, Err(CrawlFailure::new(CrawlFailureCode::Timeout, "Site crawl timed out")));
    }
}
