use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use finds_application::testing::ManualClock;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::uri::SiteHost;
use tokio::time::Instant;

use crate::network::{Network, PublicAddresses, Response};
use crate::web::WebFailure;
use crate::{SourceConfig, Sources};

pub type Scripted = Result<Response, WebFailure>;

pub const NOW: &str = "2026-09-22T00:00:00Z";
pub const ALLOW_ALL: &str = "user-agent: *\nallow: /";

#[derive(Clone, Copy)]
pub struct Request {
    pub accept: &'static str,
    pub at: Instant,
}

pub struct Script {
    addresses: Result<Vec<IpAddr>, String>,
    responses: Mutex<VecDeque<(String, Scripted)>>,
    requests: Mutex<Vec<Request>>,
    latency: Mutex<Duration>,
}

impl Script {
    pub fn new<'a>(responses: impl IntoIterator<Item = (&'a str, Scripted)>) -> Arc<Self> {
        Arc::new(Self {
            addresses: Ok(vec!["93.184.216.34".parse().unwrap()]),
            responses: Mutex::new(responses.into_iter().map(|(url, response)| (url.to_owned(), response)).collect()),
            requests: Mutex::default(),
            latency: Mutex::default(),
        })
    }

    pub fn resolving(addresses: Result<Vec<IpAddr>, String>) -> Arc<Self> {
        Arc::new(Self { addresses, responses: Mutex::default(), requests: Mutex::default(), latency: Mutex::default() })
    }

    pub fn set_latency(&self, latency: Duration) {
        *self.latency.lock().unwrap() = latency;
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn assert_finished(&self) {
        let remaining: Vec<_> = self.responses.lock().unwrap().iter().map(|(url, _)| url.clone()).collect();
        assert!(remaining.is_empty(), "never requested: {remaining:?}");
    }
}

#[async_trait]
impl Network for Script {
    async fn resolve(&self, _: &SiteHost) -> Result<Vec<IpAddr>, String> {
        self.addresses.clone()
    }

    async fn get(&self, url: &SiteUrl, accept: &'static str, _: PublicAddresses) -> Scripted {
        self.requests.lock().unwrap().push(Request { accept, at: Instant::now() });
        let next = self.responses.lock().unwrap().pop_front();
        let (expected, response) = next.unwrap_or_else(|| panic!("unexpected request to {}", url.as_str()));
        assert_eq!(url.as_str(), expected);
        let latency = *self.latency.lock().unwrap();
        tokio::time::sleep(latency).await;
        response
    }
}

pub fn status(status: u16, body: &str) -> Scripted {
    Ok(Response { status, location: None, body: body.as_bytes().to_vec() })
}

pub fn ok(body: &str) -> Scripted {
    status(200, body)
}

pub fn redirect(location: &str) -> Scripted {
    Ok(Response { status: 302, location: Some(location.to_owned()), body: Vec::new() })
}

pub fn timeout(reason: &str) -> Scripted {
    Err(WebFailure::Timeout(reason.to_owned()))
}

pub fn url(value: &str) -> SiteUrl {
    SiteUrl::parse(value).unwrap()
}

pub fn host(value: &str) -> SiteHost {
    SiteHost::new(value).unwrap()
}

pub fn site(base_url: &str, provider: SourceProvider) -> CareerSite {
    let id = CareerSiteId::new(1).unwrap();
    CareerSite::new(id, url(base_url), provider, "Acme".into(), CrawlSettings::default(), None).unwrap()
}

pub fn sources(script: &Arc<Script>) -> Sources {
    let clock = Arc::new(ManualClock::new(NOW.parse().unwrap()));
    Sources::over(script.clone(), SourceConfig::default(), clock)
}
