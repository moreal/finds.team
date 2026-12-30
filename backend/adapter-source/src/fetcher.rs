use std::collections::HashMap;
use std::sync::Arc;

use finds_application::crawl::{CrawlFailure, CrawlFailureCode};
use finds_domain::career::SiteUrl;
use finds_domain::posting::RawPosting;
use finds_domain::uri::SiteHost;

use crate::SourceConfig;
use crate::network::Network;
use crate::robots::{RobotsCache, RobotsPolicy, path_and_query};
use crate::web::{Page, Web, WebFailure};

pub struct Fetcher {
    pub config: SourceConfig,
    pub web: Web,
    robots: RobotsCache,
}

impl Fetcher {
    pub fn new(network: Arc<dyn Network>, config: SourceConfig) -> Self {
        Self { web: Web::new(network, &config), robots: RobotsCache::new(&config), config }
    }

    pub async fn robots(&self, host: &SiteHost) -> Result<Arc<RobotsPolicy>, CrawlFailure> {
        let policy = self.robots.policy(&self.web, host).await;
        policy.map_err(|failure| CrawlFailure::new(CrawlFailureCode::RobotsUnavailable, failure.to_string()))
    }

    pub async fn read_permitted(&self, url: &SiteUrl, accept: &'static str) -> Result<Page, CrawlFailure> {
        let path = path_and_query(url);
        if !self.robots(url.host()).await?.allows(&path) {
            return Err(CrawlFailure::new(CrawlFailureCode::RobotsDenied, format!("robots.txt denied {path}")));
        }
        let page = self.web.get(url, accept).await.map_err(|failure| {
            let code = match failure {
                WebFailure::Timeout(_) => CrawlFailureCode::Timeout,
                _ => CrawlFailureCode::SourceFetchFailed,
            };
            CrawlFailure::new(code, failure.to_string())
        })?;
        if !page.is_success() {
            let message = format!("Source returned HTTP {}", page.status);
            return Err(CrawlFailure::new(CrawlFailureCode::SourceFetchFailed, message));
        }
        Ok(page)
    }
}

/// `path` must be empty or start with a slash and contain only characters legal in a URL.
pub fn https_url(host: &SiteHost, path: &str) -> SiteUrl {
    SiteUrl::parse(&format!("https://{host}{path}")).expect("a site host and a legal path form a site URL")
}

pub fn parse_failure(message: &str) -> CrawlFailure {
    CrawlFailure::new(CrawlFailureCode::ParseFailed, message)
}

pub fn require_unique_keys(provider: &str, postings: Vec<RawPosting>) -> Result<Vec<RawPosting>, CrawlFailure> {
    let mut counts = HashMap::<_, usize>::new();
    for posting in &postings {
        *counts.entry(posting.external_key()).or_default() += 1;
    }
    let duplicate = postings.iter().map(RawPosting::external_key).find(|key| counts[key] > 1);
    match duplicate {
        Some(key) => {
            let message = format!("Duplicate {provider} key {key}");
            Err(CrawlFailure::new(CrawlFailureCode::DuplicateExternalKey, message))
        }
        None => Ok(postings),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{ALLOW_ALL, Script, Scripted, ok, status, timeout, url};

    #[tokio::test(start_paused = true)]
    async fn every_reason_a_page_cannot_be_read_has_its_own_code_and_message() {
        use CrawlFailureCode::*;
        let cases: [(Scripted, Option<Scripted>, _, _); 6] = [
            (timeout("slow"), None, RobotsUnavailable, "slow"),
            (status(503, ""), None, RobotsUnavailable, "robots.txt returned HTTP 503"),
            (ok("user-agent: *\ndisallow: /o"), None, RobotsDenied, "robots.txt denied /o/1?q=2"),
            (ok(ALLOW_ALL), Some(timeout("slow")), Timeout, "slow"),
            (ok(ALLOW_ALL), Some(Err(WebFailure::TooLarge(9))), SourceFetchFailed, "Response exceeded 9 bytes"),
            (ok(ALLOW_ALL), Some(status(404, "secret")), SourceFetchFailed, "Source returned HTTP 404"),
        ];
        for (robots, page, code, message) in cases {
            let pages = page.map(|page| ("https://jobs.example/o/1?q=2", page));
            let script = Script::new([("https://jobs.example/robots.txt", robots)].into_iter().chain(pages));
            let fetcher = Fetcher::new(script.clone(), SourceConfig::default());
            let failure = fetcher.read_permitted(&url("https://jobs.example/o/1?q=2"), "text/html").await.err();
            assert_eq!(failure, Some(CrawlFailure::new(code, message)));
            script.assert_finished();
        }
    }
}
