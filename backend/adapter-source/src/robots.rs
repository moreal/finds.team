use std::sync::Arc;
use std::time::Duration;

use finds_domain::career::SiteUrl;
use finds_domain::text::{lines, trim};
use finds_domain::uri::SiteHost;
use tokio::time::Instant;

use crate::SourceConfig;
use crate::fetcher::https_url;
use crate::web::{PerHost, Web, WebFailure};

#[derive(Debug, Default)]
pub struct RobotsPolicy {
    rules: Vec<Rule>,
    sitemaps: Vec<String>,
}

#[derive(Clone, Debug)]
struct Rule {
    allow: bool,
    pattern: String,
    anchored: bool,
}

#[derive(Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
}

impl RobotsPolicy {
    fn parse(content: &str, product_token: &str) -> Self {
        let mut groups = vec![Group::default()];
        let mut sitemaps = Vec::new();
        for line in lines(content) {
            let line = line.split_once('#').map_or(line, |(rule, _)| rule);
            let Some((field, value)) = line.split_once(':') else { continue };
            let value = trim(value);
            let field = trim(field).to_lowercase();
            if field == "user-agent" && groups.last().is_some_and(|group| !group.rules.is_empty()) {
                groups.push(Group::default());
            }
            let Some(group) = groups.last_mut() else { continue };
            match field.as_str() {
                "user-agent" => group.agents.push(value.to_lowercase()),
                "allow" | "disallow" if !group.agents.is_empty() && !value.is_empty() => {
                    group.rules.push(Rule::new(field == "allow", value));
                }
                "sitemap" if !value.is_empty() => sitemaps.push(value.to_owned()),
                _ => {}
            }
        }
        let product_token = product_token.to_lowercase();
        let naming = |agent: &str| groups.iter().filter(|group| group.agents.iter().any(|a| a == agent)).collect();
        let mut applicable: Vec<_> = naming(&product_token);
        if applicable.is_empty() {
            applicable = naming("*");
        }
        Self { rules: applicable.into_iter().flat_map(|group| group.rules.clone()).collect(), sitemaps }
    }

    /// The longest matching rule decides, and allowing wins a tie.
    pub fn allows(&self, path_and_query: &str) -> bool {
        if path_and_query.split('?').next() == Some("/robots.txt") {
            return true;
        }
        let path = normalize_percent_encoding(path_and_query);
        self.rules
            .iter()
            .filter(|rule| rule.matches(&path))
            .map(|rule| (rule.specificity(), rule.allow))
            .max()
            .is_none_or(|(_, allow)| allow)
    }

    pub fn sitemaps(&self, host: &SiteHost) -> Vec<SiteUrl> {
        let mut sitemaps = Vec::new();
        for url in self.sitemaps.iter().filter_map(|sitemap| SiteUrl::parse(sitemap).ok()) {
            if url.host() == host && !sitemaps.contains(&url) {
                sitemaps.push(url);
            }
        }
        sitemaps
    }
}

impl Rule {
    fn new(allow: bool, value: &str) -> Self {
        let normalized = normalize_percent_encoding(value);
        let anchored = normalized.ends_with('$');
        let pattern = normalized.strip_suffix('$').unwrap_or(&normalized).to_owned();
        Self { allow, pattern, anchored }
    }

    fn specificity(&self) -> usize {
        self.pattern.chars().filter(|c| *c != '*').count()
    }

    fn matches(&self, path: &str) -> bool {
        let Some((prefix, wildcards)) = self.pattern.split_once('*') else {
            return if self.anchored { path == self.pattern } else { path.starts_with(&self.pattern) };
        };
        let Some(mut rest) = path.strip_prefix(prefix) else { return false };
        let (middle, last) = wildcards.rsplit_once('*').unwrap_or(("", wildcards));
        for part in middle.split('*') {
            match rest.split_once(part) {
                Some((_, after)) => rest = after,
                None => return false,
            }
        }
        if self.anchored { rest.ends_with(last) } else { rest.contains(last) }
    }
}

pub fn path_and_query(url: &SiteUrl) -> String {
    let start = "https://".len() + url.host().as_str().len();
    let path_and_query = &url.as_str()[start..];
    if path_and_query.starts_with('/') { path_and_query.to_owned() } else { format!("/{path_and_query}") }
}

fn normalize_percent_encoding(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        normalized.push_str(&rest[..start]);
        rest = &rest[start..];
        let hex = rest.get(1..3).filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()).map(char::from) {
            Some(c) if c.is_ascii_alphanumeric() || "-._~".contains(c) => normalized.push(c),
            Some(_) => normalized.push_str(&rest[..3].to_ascii_uppercase()),
            None => {
                normalized.push('%');
                rest = &rest[1..];
                continue;
            }
        }
        rest = &rest[3..];
    }
    normalized + rest
}

struct CacheEntry {
    policy: Result<Arc<RobotsPolicy>, WebFailure>,
    expires_at: Instant,
}

pub struct RobotsCache {
    product_token: String,
    success_ttl: Duration,
    failure_ttl: Duration,
    entries: PerHost<Option<CacheEntry>>,
}

impl RobotsCache {
    pub fn new(config: &SourceConfig) -> Self {
        Self {
            product_token: config.robots_product_token.clone(),
            success_ttl: config.robots_success_ttl,
            failure_ttl: config.robots_failure_ttl,
            entries: PerHost::default(),
        }
    }

    pub async fn policy(&self, web: &Web, host: &SiteHost) -> Result<Arc<RobotsPolicy>, WebFailure> {
        let entry = self.entries.get(host);
        let mut entry = entry.lock().await;
        let now = Instant::now();
        if let Some(cached) = entry.as_ref().filter(|cached| cached.expires_at > now) {
            return cached.policy.clone();
        }
        let policy = self.fetch(web, host).await.map(Arc::new);
        let ttl = if policy.is_ok() { self.success_ttl } else { self.failure_ttl };
        *entry = Some(CacheEntry { policy: policy.clone(), expires_at: now + ttl });
        policy
    }

    async fn fetch(&self, web: &Web, host: &SiteHost) -> Result<RobotsPolicy, WebFailure> {
        let page = web.get_within_host(&https_url(host, "/robots.txt"), "text/plain").await?;
        match page.status {
            200..=299 => Ok(RobotsPolicy::parse(&page.text(), &self.product_token)),
            429 => Err(WebFailure::transport("robots.txt returned HTTP 429")),
            400..=499 => Ok(RobotsPolicy::default()),
            status => Err(WebFailure::transport(&format!("robots.txt returned HTTP {status}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{ALLOW_ALL, Script, host, ok, status, timeout, url};

    #[test]
    fn groups_naming_the_product_combine_and_replace_the_wildcard_group() {
        let content = "User-agent: *\nDisallow: /\n\n\
            User-Agent: finds\r\nDisallow: /private\rUser-agent: FINDS\nAllow: /private/public\n\n\
            User-agent: finds_team\nDisallow: /admin\n\n\
            User-agent: idle";
        for (product, path, allowed) in [
            ("finds_team", "/jobs", true),
            ("finds_team", "/admin/panel", false),
            ("Finds", "/private/public/1", true),
            ("finds", "/private/1", false),
            ("idle", "/jobs", true),
            ("other", "/jobs", false),
        ] {
            assert_eq!(RobotsPolicy::parse(content, product).allows(path), allowed, "{product} {path}");
        }
    }

    #[test]
    fn consecutive_agents_share_rules_and_rules_without_an_agent_are_ignored() {
        let content = "disallow: /orphan\nuser-agent: a\nsitemap: /ignored\nuser-agent: b\ndisallow: /shared\n\
            user-agent: c\ndisallow:\nuser-agent: *\ndisallow: /joined";
        for (product, path, allowed) in [
            ("a", "/shared", false),
            ("b", "/shared", false),
            ("a", "/orphan", true),
            ("c", "/joined", false),
            ("other", "/orphan", true),
        ] {
            assert_eq!(RobotsPolicy::parse(content, product).allows(path), allowed, "{product} {path}");
        }
    }

    #[test]
    fn longest_rule_wins_and_allow_wins_a_tie() {
        let content = "user-agent: * # everyone\n\
            disallow: /jobs/*/apply$\nallow: /jobs/public/apply$\ndisallow: /same\nallow: /same\n\
            disallow:\ndisallow: /caf%c3%a9\ndisallow: /~private\ndisallow: /a*b*c$\ndisallow: /*?page=\n\
            disallow: /exact$\ndisallow: /robots.txt";
        let policy = RobotsPolicy::parse(content, "finds_team");
        for (path, allowed) in [
            ("/jobs/123/apply", false),
            ("/jobs/123/apply?from=home", true),
            ("/jobs/public/apply", true),
            ("/same", true),
            ("/caf%C3%A9", false),
            ("/%7Eprivate", false),
            ("/%7eprivate/%zz%", false),
            ("/axbxcxc", false),
            ("/acb", true),
            ("/abcd", true),
            ("/list?page=2", false),
            ("/exact", false),
            ("/exact/more", true),
            ("/robots.txt?x", true),
            ("/public", true),
        ] {
            assert_eq!(policy.allows(path), allowed, "{path}");
        }
    }

    fn cache() -> RobotsCache {
        RobotsCache::new(&SourceConfig { robots_product_token: "finds_team".into(), ..SourceConfig::default() })
    }

    #[tokio::test]
    async fn one_fetch_serves_concurrent_readers_and_lists_only_same_host_sitemaps() {
        let content = "Sitemap: https://jobs.example/sitemap.xml\nuser-agent: finds_team\ndisallow: /private\n\
            sitemap: https://jobs.example/jobs.xml # current\nsitemap: https://foreign.example/jobs.xml\n\
            sitemap: https://jobs.example/jobs.xml/\nsitemap: relative.xml";
        let script = Script::new([("https://jobs.example/robots.txt", ok(content))]);
        let web = Web::new(script.clone(), &SourceConfig::default());
        let (cache, host) = (cache(), host("jobs.example"));
        let (first, second) = tokio::join!(cache.policy(&web, &host), cache.policy(&web, &host));
        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            first.sitemaps(&host),
            [url("https://jobs.example/sitemap.xml"), url("https://jobs.example/jobs.xml")]
        );
        assert!(first.allows("/jobs") && !first.allows("/private/1"));
        assert_eq!(script.requests()[0].accept, "text/plain");
    }

    #[tokio::test(start_paused = true)]
    async fn policies_and_failures_expire_separately() {
        const ROBOTS: &str = "https://jobs.example/robots.txt";
        let script = Script::new([(ROBOTS, ok(ALLOW_ALL)), (ROBOTS, timeout("slow")), (ROBOTS, ok(ALLOW_ALL))]);
        let web = Web::new(script.clone(), &SourceConfig::default());
        let (cache, host) = (cache(), host("jobs.example"));
        for (minutes, available, requests) in
            [(0, true, 1), (23 * 60, true, 1), (2 * 60, false, 2), (4, false, 2), (2, true, 3)]
        {
            tokio::time::advance(Duration::from_secs(minutes * 60)).await;
            assert_eq!(cache.policy(&web, &host).await.is_ok(), available);
            assert_eq!(script.requests().len(), requests);
        }
    }

    #[tokio::test]
    async fn missing_robots_allow_everything_while_other_errors_make_them_unavailable() {
        for (code, available) in [(204, true), (404, true), (403, true), (429, false), (304, false), (503, false)] {
            let script = Script::new([("https://jobs.example/robots.txt", status(code, "user-agent: *\ndisallow: /"))]);
            let web = Web::new(script, &SourceConfig::default());
            match cache().policy(&web, &host("jobs.example")).await {
                Ok(policy) => assert_eq!((available, policy.allows("/jobs")), (true, code >= 400)),
                Err(failure) => {
                    assert!(!available, "{code}");
                    assert_eq!(failure.to_string(), format!("robots.txt returned HTTP {code}"));
                }
            }
        }
    }
}
