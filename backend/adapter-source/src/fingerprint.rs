use finds_application::ports::ProviderDiscovery;
use finds_domain::career::{SiteUrl, SourceProvider};
use finds_domain::uri::SiteHost;

use crate::fetcher::{Fetcher, https_url};
use crate::html;

pub async fn detect(fetcher: &Fetcher, url: &SiteUrl) -> ProviderDiscovery {
    if let Some(provider) = managed_provider(url.host()) {
        return ProviderDiscovery::Detected(provider);
    }
    match homepage_providers(fetcher, url.host()).await {
        Err(reason) => ProviderDiscovery::Failed(reason),
        Ok(providers) => match providers[..] {
            [] => ProviderDiscovery::Unsupported,
            [provider] => ProviderDiscovery::Detected(provider),
            _ => ProviderDiscovery::Ambiguous(providers),
        },
    }
}

fn managed_provider(host: &SiteHost) -> Option<SourceProvider> {
    let (tenant, domain) = host.as_str().split_once('.')?;
    match domain {
        _ if tenant.is_empty() => None,
        "careers.team" => Some(SourceProvider::Flex),
        "career.greetinghr.com" => Some(SourceProvider::Greeting),
        "ninehire.site" => Some(SourceProvider::Ninehire),
        _ => None,
    }
}

async fn homepage_providers(fetcher: &Fetcher, host: &SiteHost) -> Result<Vec<SourceProvider>, String> {
    let robots = fetcher.robots(host).await.map_err(|failure| failure.message().to_owned())?;
    if !robots.allows("/") {
        return Err("robots.txt denied homepage discovery".into());
    }
    let homepage = https_url(host, "");
    let page = fetcher.web.get_within_host(&homepage, "text/html").await.map_err(|failure| failure.to_string())?;
    if !page.is_success() {
        return Err(format!("Homepage returned HTTP {}", page.status));
    }
    Ok(fingerprint(&page.text()))
}

fn fingerprint(homepage: &str) -> Vec<SourceProvider> {
    let document = html::parse(homepage);
    let data = html::next_data(&document);
    let any = |selector, attribute, matches: &dyn Fn(&str) -> bool| {
        html::select(&document, selector).iter().filter_map(|element| element.attr(attribute)).any(matches)
    };
    let mentions = |domain: &'static str| move |value: &str| value.to_ascii_lowercase().contains(domain);

    let flex = data.contains("recruitingSiteResponse") && data.contains("customerIdHash");
    let greeting = data.contains("dehydratedState") && any("script[src]", "src", &mentions("greetinghr.com"));
    let ninehire = (any("[src]", "src", &mentions("ninehire.com"))
        || any("[content]", "content", &mentions("ninehire.com")))
        && any("script[src]", "src", &|src| src.contains("/_next/static/") && src.contains("chunks/pages/"));
    [(flex, SourceProvider::Flex), (greeting, SourceProvider::Greeting), (ninehire, SourceProvider::Ninehire)]
        .into_iter()
        .filter_map(|(matches, provider)| matches.then_some(provider))
        .collect()
}

#[cfg(test)]
mod tests {
    use finds_application::ports::SourceDiscovery;

    use super::*;
    use crate::testing::{ALLOW_ALL, Script, Scripted, ok, sources, status, timeout, url};

    const FLEX: &str = include_str!("../tests/fixtures/discovery/flex.html");
    const GREETING: &str = include_str!("../tests/fixtures/discovery/greeting.html");
    const NINEHIRE: &str = include_str!("../tests/fixtures/discovery/ninehire.html");

    async fn detected(target: &str, robots: Scripted, homepage: Option<Scripted>) -> ProviderDiscovery {
        let homepage = homepage.map(|homepage| ("https://jobs.example", homepage));
        let script = Script::new([("https://jobs.example/robots.txt", robots)].into_iter().chain(homepage));
        let discovery = sources(&script).detect(&url(target)).await;
        script.assert_finished();
        discovery
    }

    #[tokio::test]
    async fn managed_hosts_are_detected_without_a_request() {
        for (target, provider) in [
            ("https://acme.careers.team/jobs", SourceProvider::Flex),
            ("https://acme.career.greetinghr.com", SourceProvider::Greeting),
            ("https://acme.ninehire.site", SourceProvider::Ninehire),
        ] {
            let discovery = sources(&Script::new([])).detect(&url(target)).await;
            assert_eq!(discovery, ProviderDiscovery::Detected(provider));
        }
        for unmanaged in ["careers.team", "a.b.careers.team", "acme.careers.team.example", "greetinghr.com"] {
            assert_eq!(managed_provider(url(&format!("https://{unmanaged}")).host()), None, "{unmanaged}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn custom_domains_are_fingerprinted_by_their_homepage() {
        for (html, expected) in [
            (FLEX.to_owned(), ProviderDiscovery::Detected(SourceProvider::Flex)),
            (GREETING.to_owned(), ProviderDiscovery::Detected(SourceProvider::Greeting)),
            (
                GREETING.replace("greetinghr.com", "GreetingHR.com"),
                ProviderDiscovery::Detected(SourceProvider::Greeting),
            ),
            (NINEHIRE.to_owned(), ProviderDiscovery::Detected(SourceProvider::Ninehire)),
            (
                format!("{FLEX}{NINEHIRE}"),
                ProviderDiscovery::Ambiguous(vec![SourceProvider::Flex, SourceProvider::Ninehire]),
            ),
            (GREETING.replace("dehydratedState", "state"), ProviderDiscovery::Unsupported),
            (NINEHIRE.replace("chunks/pages/", "chunks/"), ProviderDiscovery::Unsupported),
            (NINEHIRE.replace("ninehire.com", "example.com"), ProviderDiscovery::Unsupported),
            ("<html><title>Jobs</title></html>".to_owned(), ProviderDiscovery::Unsupported),
        ] {
            let discovery = detected("https://jobs.example/supplied/path", ok(ALLOW_ALL), Some(ok(&html))).await;
            assert_eq!(discovery, expected, "{html}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreadable_homepage_reports_why() {
        for (robots, homepage, reason) in [
            (timeout("robots timeout"), None, "robots timeout"),
            (ok("user-agent: *\ndisallow: /"), None, "robots.txt denied homepage discovery"),
            (ok(ALLOW_ALL), Some(timeout("slow")), "slow"),
            (ok(ALLOW_ALL), Some(status(500, "secret")), "Homepage returned HTTP 500"),
        ] {
            let discovery = detected("https://jobs.example", robots, homepage).await;
            assert_eq!(discovery, ProviderDiscovery::Failed(reason.into()));
        }
    }
}
