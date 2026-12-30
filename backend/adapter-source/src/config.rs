use std::time::Duration;

use finds_domain::Invalid;
use finds_domain::career::SiteUrl;

const MIB: usize = 1024 * 1024;
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// The defaults are the production settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceConfig {
    pub user_agent_product: String,
    /// The `User-agent` name this crawler obeys in robots.txt.
    pub robots_product_token: String,
    pub contact_url: SiteUrl,
    /// Covers TCP and TLS establishment.
    pub connect_timeout: Duration,
    /// Covers one request from connecting to the last body byte, excluding time spent waiting for
    /// the host's turn.
    pub request_timeout: Duration,
    pub site_timeout: Duration,
    /// The minimum time between the starts of two requests to the same host.
    pub minimum_host_spacing: Duration,
    /// Applies to the decompressed body.
    pub maximum_response_bytes: usize,
    pub maximum_redirects: usize,
    pub robots_success_ttl: Duration,
    pub robots_failure_ttl: Duration,
    pub sitemap_maximum_depth: usize,
    pub sitemap_maximum_documents: usize,
    pub sitemap_maximum_urls: usize,
    pub sitemap_maximum_total_bytes: usize,
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            user_agent_product: "finds.team".into(),
            robots_product_token: "findsteam".into(),
            contact_url: SiteUrl::parse("https://finds.team/contact").expect("a valid constant URL"),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(20),
            site_timeout: Duration::from_secs(60),
            minimum_host_spacing: Duration::from_millis(500),
            maximum_response_bytes: 5 * MIB,
            maximum_redirects: 5,
            robots_success_ttl: DAY,
            robots_failure_ttl: Duration::from_secs(300),
            sitemap_maximum_depth: 4,
            sitemap_maximum_documents: 100,
            sitemap_maximum_urls: 50_000,
            sitemap_maximum_total_bytes: 20 * MIB,
        }
    }
}

impl SourceConfig {
    pub(crate) fn validate(&self) -> Result<(), Invalid> {
        let non_empty_of = |value: &str, allowed: fn(char) -> bool| !value.is_empty() && value.chars().all(allowed);
        let within = |value: Duration, maximum: Duration| !value.is_zero() && value <= maximum;
        for (valid, message) in [
            (
                non_empty_of(&self.user_agent_product, |c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                "Source product must contain only letters, digits, dot, underscore, or hyphen",
            ),
            (
                non_empty_of(&self.robots_product_token, |c| c.is_ascii_alphabetic() || "_-".contains(c)),
                "Robots product token must contain only letters, underscore, or hyphen",
            ),
            (self.contact_url.as_str().is_ascii(), "Source contact URL must be ASCII"),
            (within(self.connect_timeout, MINUTE), "Connect timeout must be positive and no greater than 1 minute"),
            (
                within(self.request_timeout, 5 * MINUTE),
                "Request timeout must be positive and no greater than 5 minutes",
            ),
            (within(self.site_timeout, HOUR), "Site timeout must be positive and no greater than 1 hour"),
            (
                within(self.minimum_host_spacing, MINUTE),
                "Minimum host spacing must be positive and no greater than 1 minute",
            ),
            (self.maximum_response_bytes >= 500 * 1024, "robots.txt response limit must be at least 500 KiB"),
            (self.maximum_response_bytes <= 50 * MIB, "Response byte limit must not exceed 52428800"),
            (self.maximum_redirects <= 10, "Redirect limit must be between 0 and 10"),
            (within(self.robots_success_ttl, DAY), "Robots success TTL must be positive and no greater than 24 hours"),
            (
                within(self.robots_failure_ttl, HOUR),
                "Robots unavailable TTL must be positive and no greater than 1 hour",
            ),
            ((1..=10).contains(&self.sitemap_maximum_depth), "Sitemap depth limit must be between 1 and 10"),
            ((1..=1000).contains(&self.sitemap_maximum_documents), "Sitemap document limit must be between 1 and 1000"),
            ((1..=1_000_000).contains(&self.sitemap_maximum_urls), "Sitemap URL limit must be between 1 and 1000000"),
            (
                (1..=200 * MIB).contains(&self.sitemap_maximum_total_bytes),
                "Sitemap total byte limit must be between 1 and 209715200",
            ),
        ] {
            if !valid {
                return Err(Invalid(message));
            }
        }
        Ok(())
    }
}
