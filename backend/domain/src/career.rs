use std::time::Duration;

use crate::text::is_blank;
use crate::uri::{HttpsUrl, SiteHost};
use crate::{Invalid, require};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CareerSiteId(i64);

impl CareerSiteId {
    pub fn new(value: i64) -> Result<Self, Invalid> {
        require(value > 0, "Career-site ID must be positive")?;
        Ok(Self(value))
    }

    pub fn value(self) -> i64 {
        self.0
    }
}

crate::named_enum! {
    pub enum SourceProvider {
        Flex => "FLEX",
        Greeting => "GREETING",
        Ninehire => "NINEHIRE",
    }
}

/// A career site's canonical base URL. Trailing slashes are insignificant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SiteUrl(HttpsUrl);

impl SiteUrl {
    pub fn parse(value: &str) -> Result<Self, Invalid> {
        HttpsUrl::parse(value, true).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn host(&self) -> &SiteHost {
        self.0.host()
    }

    pub fn path(&self) -> &str {
        self.0.path()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrawlSettings {
    successful_interval: Duration,
    enabled: bool,
}

impl CrawlSettings {
    const MAX_SUCCESSFUL_INTERVAL: Duration = Duration::from_secs(365 * 86_400);

    pub fn new(successful_interval: Duration, enabled: bool) -> Result<Self, Invalid> {
        require(!successful_interval.is_zero(), "Successful crawl interval must be positive")?;
        require(
            successful_interval <= Self::MAX_SUCCESSFUL_INTERVAL,
            "Successful crawl interval must not exceed 365 days",
        )?;
        Ok(Self { successful_interval, enabled })
    }

    pub fn successful_interval(self) -> Duration {
        self.successful_interval
    }

    pub fn enabled(self) -> bool {
        self.enabled
    }
}

impl Default for CrawlSettings {
    fn default() -> Self {
        Self { successful_interval: Duration::from_secs(6 * 3600), enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CareerSite {
    pub id: CareerSiteId,
    pub canonical_base_url: SiteUrl,
    pub provider: SourceProvider,
    display_name: String,
    pub crawl_settings: CrawlSettings,
    pub slug: Option<String>,
}

impl CareerSite {
    pub fn new(
        id: CareerSiteId,
        canonical_base_url: SiteUrl,
        provider: SourceProvider,
        display_name: String,
        crawl_settings: CrawlSettings,
        slug: Option<String>,
    ) -> Result<Self, Invalid> {
        require(!is_blank(&display_name), "Career-site display name must not be blank")?;
        Ok(Self { id, canonical_base_url, provider, display_name, crawl_settings, slug })
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_scheme_idna_host_and_trailing_slash() {
        let url = SiteUrl::parse("HTTPS://채용.example/path/").unwrap();
        assert_eq!(url.host().as_str(), "xn--oo5bn6h.example");
        assert_eq!(url.path(), "/path");
        assert_eq!(url.as_str(), "https://xn--oo5bn6h.example/path");
        assert_eq!(SiteUrl::parse("https://jobs.example/").unwrap().as_str(), "https://jobs.example/");
    }

    #[test]
    fn rejects_unsafe_site_urls() {
        for value in [
            "http://jobs.example",
            "//jobs.example",
            "https://user@jobs.example",
            "https://jobs.example:8443",
            "https://127.0.0.1",
            "https://[::1]",
            "https://jobs.example/#fragment",
            "not a URL",
        ] {
            assert!(SiteUrl::parse(value).is_err(), "{value}");
        }
    }

    #[test]
    fn settings_identity_and_name_are_validated() {
        assert!(CrawlSettings::new(Duration::ZERO, true).is_err());
        assert!(CrawlSettings::new(Duration::from_secs(366 * 86_400), true).is_err());
        assert!(CareerSiteId::new(0).is_err());
        assert!(CareerSiteId::new(-1).is_err());
        let site = CareerSite::new(
            CareerSiteId::new(1).unwrap(),
            SiteUrl::parse("https://jobs.example").unwrap(),
            SourceProvider::Greeting,
            " ".into(),
            CrawlSettings::default(),
            None,
        );
        assert!(site.is_err());
    }
}
