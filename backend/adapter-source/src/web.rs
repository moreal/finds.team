use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use finds_domain::career::SiteUrl;
use finds_domain::text::trim;
use finds_domain::uri::SiteHost;
use tokio::time::Instant;

use crate::SourceConfig;
use crate::network::{Network, PublicAddresses, Response};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebFailure {
    #[error("Destination host {0} is not allowed")]
    ForeignHost(SiteHost),
    #[error("DNS resolution failed for {0}: {1}")]
    Unresolved(SiteHost, String),
    #[error("DNS resolution returned no addresses for {0}")]
    NoAddress(SiteHost),
    #[error("DNS resolution for {0} included a non-public address")]
    NonPublicAddress(SiteHost),
    #[error("Redirect response had no Location")]
    MissingLocation,
    #[error("Redirect target was not a safe HTTPS URL")]
    UnsafeRedirect,
    #[error("Redirect limit exceeded")]
    TooManyRedirects,
    #[error("Response exceeded {0} bytes")]
    TooLarge(usize),
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Transport(String),
}

impl WebFailure {
    pub fn transport(reason: &str) -> Self {
        Self::Transport(single_line(reason))
    }
}

fn single_line(message: &str) -> String {
    let line = message.split(['\r', '\n']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    trim(&line).chars().take(1000).collect()
}

pub struct Page {
    pub status: u16,
    pub url: SiteUrl,
    pub body: Vec<u8>,
}

impl Page {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }
}

pub struct Web {
    network: Arc<dyn Network>,
    maximum_redirects: usize,
    spacing: Duration,
    last_started: PerHost<Option<Instant>>,
}

impl Web {
    pub fn new(network: Arc<dyn Network>, config: &SourceConfig) -> Self {
        Self {
            network,
            maximum_redirects: config.maximum_redirects,
            spacing: config.minimum_host_spacing,
            last_started: PerHost::default(),
        }
    }

    pub async fn get_within_host(&self, url: &SiteUrl, accept: &'static str) -> Result<Page, WebFailure> {
        let mut current = url.clone();
        let mut redirects = 0;
        loop {
            if current.host() != url.host() {
                return Err(WebFailure::ForeignHost(current.host().clone()));
            }
            let Response { status, location, body } = self.request(&current, accept).await?;
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok(Page { status, url: current, body });
            }
            let location = location.ok_or(WebFailure::MissingLocation)?;
            if redirects == self.maximum_redirects {
                return Err(WebFailure::TooManyRedirects);
            }
            current = resolve_rfc2396_reference(&current, &location).ok_or(WebFailure::UnsafeRedirect)?;
            redirects += 1;
        }
    }

    async fn request(&self, url: &SiteUrl, accept: &'static str) -> Result<Response, WebFailure> {
        let host = url.host();
        let resolved = self.network.resolve(host).await;
        let resolved = resolved.map_err(|reason| WebFailure::Unresolved(host.clone(), single_line(&reason)))?;
        let addresses = PublicAddresses::check(host, resolved)?;

        let last_started = self.last_started.get(host);
        let mut last_started = last_started.lock().await;
        if let Some(last_started) = *last_started {
            tokio::time::sleep_until(last_started + self.spacing).await;
        }
        *last_started = Some(Instant::now());
        self.network.get(url, accept, addresses).await
    }
}

pub struct PerHost<T>(Mutex<HashMap<SiteHost, Arc<tokio::sync::Mutex<T>>>>);

impl<T> Default for PerHost<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T: Default> PerHost<T> {
    pub fn get(&self, host: &SiteHost) -> Arc<tokio::sync::Mutex<T>> {
        let mut hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.entry(host.clone()).or_default().clone()
    }
}

fn resolve_rfc2396_reference(base: &SiteUrl, reference: &str) -> Option<SiteUrl> {
    let hierarchy_end = reference.find(['/', '?', '#']).unwrap_or(reference.len());
    let absolute = if reference[..hierarchy_end].contains(':') {
        reference.to_owned()
    } else if reference.starts_with("//") {
        format!("https:{reference}")
    } else if reference.starts_with('/') {
        format!("https://{}{reference}", base.host())
    } else {
        let (path, suffix) = reference.split_at(reference.find(['?', '#']).unwrap_or(reference.len()));
        let directory = base.path().rfind('/').map_or("", |end| &base.path()[..=end]);
        let mut segments = Vec::new();
        for segment in directory.split('/').chain(path.split('/')) {
            match segment {
                "" | "." => {}
                ".." if segments.last().is_some_and(|last| *last != "..") => {
                    segments.pop();
                }
                _ => segments.push(segment),
            }
        }
        let root = if directory.is_empty() && path.is_empty() { "" } else { "/" };
        format!("https://{}{root}{}{suffix}", base.host(), segments.join("/"))
    };
    SiteUrl::parse(&absolute).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Script, host, ok, redirect, url};

    fn web(script: &Arc<Script>, config: SourceConfig) -> Web {
        Web::new(script.clone(), &config)
    }

    #[tokio::test(start_paused = true)]
    async fn redirects_stay_on_the_original_host_and_within_the_limit() {
        let script =
            Script::new([("https://jobs.example/start", redirect("/next")), ("https://jobs.example/next", ok("채용"))]);
        let page = web(&script, SourceConfig::default())
            .get_within_host(&url("https://jobs.example/start"), "text/html")
            .await;
        let page = page.unwrap();
        assert_eq!((page.text().as_ref(), page.url.as_str()), ("채용", "https://jobs.example/next"));
        script.assert_finished();

        for (location, failure) in [
            (Some("https://evil.example/next"), WebFailure::ForeignHost(host("evil.example"))),
            (Some("http://jobs.example/next"), WebFailure::UnsafeRedirect),
            (Some("https://127.0.0.1/"), WebFailure::UnsafeRedirect),
            (Some("https://jobs.example:8443/"), WebFailure::UnsafeRedirect),
            (Some("/a b"), WebFailure::UnsafeRedirect),
            (None, WebFailure::MissingLocation),
        ] {
            let response = Response { status: 302, location: location.map(Into::into), body: Vec::new() };
            let script = Script::new([("https://jobs.example/start", Ok(response))]);
            let web = web(&script, SourceConfig::default());
            assert_eq!(web.get_within_host(&url("https://jobs.example/start"), "text/html").await.err(), Some(failure));
            script.assert_finished();
        }

        let script = Script::new([
            ("https://jobs.example/0", redirect("/1")),
            ("https://jobs.example/1", redirect("/2")),
            ("https://jobs.example/2", redirect("/3")),
        ]);
        let web = web(&script, SourceConfig { maximum_redirects: 2, ..SourceConfig::default() });
        let failure = web.get_within_host(&url("https://jobs.example/0"), "text/html").await.err();
        assert_eq!(failure, Some(WebFailure::TooManyRedirects));
        script.assert_finished();
    }

    #[test]
    fn redirect_references_resolve_like_stored_urls_expect() {
        for (base, reference, expected) in [
            ("https://jobs.example", "", "https://jobs.example"),
            ("https://jobs.example", "?x=1", "https://jobs.example?x=1"),
            ("https://jobs.example", "next", "https://jobs.example/next"),
            ("https://jobs.example", "../next", "https://jobs.example/../next"),
            ("https://jobs.example/a/b?q=1", "", "https://jobs.example/a"),
            ("https://jobs.example/a/b?q=1", "?x=1", "https://jobs.example/a?x=1"),
            ("https://jobs.example/a/b?q=1", "./next?y=/../z", "https://jobs.example/a/next?y=/../z"),
            ("https://jobs.example/a/b?q=1", "../next", "https://jobs.example/next"),
            ("https://jobs.example/a/b?q=1", "../../next", "https://jobs.example/../next"),
            ("https://jobs.example/a/b?q=1", "..", "https://jobs.example/"),
            ("https://jobs.example/a/b?q=1", "/x/../y", "https://jobs.example/x/../y"),
            ("https://jobs.example/a/b?q=1", "//other.example/x", "https://other.example/x"),
            ("https://jobs.example/a/b?q=1", "HTTPS://JOBS.example/z", "https://jobs.example/z"),
        ] {
            let resolved = resolve_rfc2396_reference(&url(base), reference);
            assert_eq!(resolved, Some(url(expected)), "{base} + {reference}");
        }
        for reference in ["#fragment", "https:next", "mailto:jobs@jobs.example", "//", "/%zz"] {
            assert_eq!(resolve_rfc2396_reference(&url("https://jobs.example/a"), reference), None, "{reference}");
        }
    }

    #[tokio::test]
    async fn no_request_is_sent_unless_every_resolved_address_is_public() {
        let target = url("https://jobs.example");
        for (addresses, message) in [
            (Ok(vec![]), "DNS resolution returned no addresses for jobs.example"),
            (
                Ok(vec!["93.184.216.34".parse().unwrap(), "127.0.0.1".parse().unwrap()]),
                "DNS resolution for jobs.example included a non-public address",
            ),
            (Err("dns\nsecret".to_owned()), "DNS resolution failed for jobs.example: dns secret"),
        ] {
            let script = Script::resolving(addresses);
            let failure =
                web(&script, SourceConfig::default()).get_within_host(&target, "text/html").await.err().unwrap();
            assert_eq!(failure.to_string(), message);
            assert!(script.requests().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn requests_to_one_host_are_serialized_and_spaced_by_their_starts() {
        let spacing = Duration::from_millis(500);
        let script = Script::new([
            ("https://jobs.example/a", ok("")),
            ("https://api.example/b", ok("")),
            ("https://jobs.example/c", ok("")),
        ]);
        script.set_latency(Duration::from_millis(200));
        let web = web(&script, SourceConfig::default());
        let started = Instant::now();
        let (a, b, c) = (url("https://jobs.example/a"), url("https://api.example/b"), url("https://jobs.example/c"));
        let (a, b, c) = tokio::join!(
            web.get_within_host(&a, "text/html"),
            web.get_within_host(&b, "text/html"),
            web.get_within_host(&c, "text/html")
        );
        assert!(a.is_ok() && b.is_ok() && c.is_ok());
        let starts: Vec<_> = script.requests().iter().map(|request| request.at - started).collect();
        assert_eq!(starts, [Duration::ZERO, Duration::ZERO, spacing]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_response_blocks_its_host_and_a_cancelled_one_releases_it() {
        let script = Script::new([("https://jobs.example/a", ok("")), ("https://jobs.example/b", ok(""))]);
        script.set_latency(Duration::from_secs(3));
        let web = web(&script, SourceConfig::default());
        let started = Instant::now();
        let cancelled = url("https://jobs.example/a");
        let cancelled = tokio::time::timeout(Duration::from_secs(1), web.get_within_host(&cancelled, "text/html"));
        let next = url("https://jobs.example/b");
        let (cancelled, next) = tokio::join!(cancelled, web.get_within_host(&next, "text/html"));
        assert!(cancelled.is_err() && next.is_ok());
        assert_eq!(script.requests()[1].at - started, Duration::from_secs(1));
    }

    #[tokio::test]
    async fn transport_failures_are_reported_on_one_line() {
        let script = Script::new([("https://jobs.example", Err(WebFailure::transport("\nsocket\r\nsecret\n")))]);
        let failure =
            web(&script, SourceConfig::default()).get_within_host(&url("https://jobs.example"), "text/html").await;
        assert_eq!(failure.err().unwrap().to_string(), "socket secret");
    }
}
