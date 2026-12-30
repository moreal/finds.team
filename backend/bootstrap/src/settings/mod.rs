//! Typed settings, completely validated before anything is opened.

mod mail;
mod properties;
mod security;

use std::time::Duration;

use adapter_persistence::PgConnectOptions;
use adapter_source::SourceConfig;
use finds_application::crawl::CrawlPolicy;
use finds_domain::career::{CrawlSettings, SiteUrl};
use finds_domain::crawl::{ClosePolicy, RetryPolicy};

pub use mail::{MailSettings, ProviderSettings};
pub use properties::{Properties, SettingsError};
pub use security::SecuritySettings;

pub struct Settings {
    pub port: u16,
    pub runtime_database: PgConnectOptions,
    pub migration_database: PgConnectOptions,
    pub source: SourceConfig,
    pub crawl: CrawlSchedule,
    pub security: SecuritySettings,
    pub mail: MailSettings,
    pub graphql_maximum_bytes: usize,
    pub maintenance_interval: Duration,
}

pub struct CrawlSchedule {
    pub scan_interval: Duration,
    pub dispatch_limit: usize,
    pub concurrency: usize,
    pub policy: CrawlPolicy,
    pub default_site_settings: CrawlSettings,
}

/// `SPRING_PROFILES_ACTIVE` keeps its name so existing deployments start unchanged.
struct Profiles<'a>(Vec<&'a str>);

impl Profiles<'_> {
    fn is_production(&self) -> bool {
        self.0.iter().any(|profile| matches!(*profile, "prod" | "production"))
    }

    /// Whether every profile is a local one, so an unknown profile never relaxes security.
    fn is_local(&self) -> bool {
        !self.0.is_empty() && self.0.iter().all(|profile| matches!(*profile, "dev" | "test"))
    }

    fn is_development(&self) -> bool {
        !self.is_production() && self.0.iter().any(|profile| matches!(*profile, "dev" | "test"))
    }
}

fn require(condition: bool, setting: &str, problem: &'static str) -> Result<(), SettingsError> {
    if condition { Ok(()) } else { Err(SettingsError::new(setting, problem)) }
}

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

impl Settings {
    pub fn load(properties: &Properties) -> Result<Self, SettingsError> {
        let profiles = Profiles(properties.list("spring.profiles.active", ""));
        let (runtime_database, migration_database) = databases(properties, &profiles)?;
        let graphql_maximum_bytes = properties.number("finds.graphql.maximum-request-bytes", "", 65_536)?;
        let allowed = (1024..=1_048_576).contains(&graphql_maximum_bytes);
        require(allowed, "finds.graphql.maximum-request-bytes", "must be between 1024 and 1048576")?;
        Ok(Self {
            port: properties.number("server.port", "", 8080)?,
            runtime_database,
            migration_database,
            source: source(properties)?,
            crawl: crawl(properties)?,
            security: SecuritySettings::load(properties, &profiles)?,
            mail: MailSettings::load(properties, &profiles)?,
            graphql_maximum_bytes,
            maintenance_interval: properties.interval("finds.audit.maintenance-interval", MINUTE)?,
        })
    }
}

fn databases(
    properties: &Properties,
    profiles: &Profiles<'_>,
) -> Result<(PgConnectOptions, PgConnectOptions), SettingsError> {
    const DEFAULT_URL: &str = "jdbc:postgresql://localhost:55432/finds_team";
    let url = properties.text("spring.datasource.url", "FINDS_DB_URL").unwrap_or(DEFAULT_URL);
    let user = properties.text("spring.datasource.username", "FINDS_DB_USER").unwrap_or("finds_app");
    let password = properties.text("spring.datasource.password", "FINDS_DB_PASSWORD").unwrap_or("finds");
    let migration_url = properties.text("spring.flyway.url", "FINDS_MIGRATION_DB_URL").unwrap_or(url);
    let migration_user = properties.text("spring.flyway.user", "FINDS_MIGRATION_DB_USER").unwrap_or("finds_migrator");
    let migration_password =
        properties.text("spring.flyway.password", "FINDS_MIGRATION_DB_PASSWORD").unwrap_or("finds");
    require(
        !profiles.is_production() || user != migration_user,
        "spring.flyway.user",
        "Production requires distinct migration and runtime database usernames",
    )?;
    let options = |setting, url: &str, user, password| {
        let url = url.strip_prefix("jdbc:").unwrap_or(url);
        let is_postgres = url.starts_with("postgresql://") || url.starts_with("postgres://");
        let options = url.parse::<PgConnectOptions>().ok().filter(|_| is_postgres);
        options
            .map(|options| options.username(user).password(password).application_name("finds.team"))
            .ok_or(SettingsError::new(setting, "must be a PostgreSQL URL"))
    };
    Ok((
        options("spring.datasource.url", url, user, password)?,
        options("spring.flyway.url", migration_url, migration_user, migration_password)?,
    ))
}

fn source(properties: &Properties) -> Result<SourceConfig, SettingsError> {
    let default = SourceConfig::default();
    let name = |setting: &str| format!("finds.source.{setting}");
    let size = |setting: &str, default: usize| properties.number(&name(setting), "", default);
    let duration = |setting: &str, default| properties.duration(&name(setting), default);
    let text =
        |setting: &str, alias, default: String| properties.text(&name(setting), alias).map_or(default, str::to_owned);
    Ok(SourceConfig {
        user_agent_product: text("user-agent-product", "FINDS_USER_AGENT_PRODUCT", default.user_agent_product),
        robots_product_token: text("robots-product-token", "FINDS_ROBOTS_PRODUCT_TOKEN", default.robots_product_token),
        contact_url: properties.parsed(&name("contact-url"), "FINDS_CONTACT_URL", default.contact_url, |value| {
            SiteUrl::parse(value).ok()
        })?,
        connect_timeout: duration("connect-timeout", default.connect_timeout)?,
        request_timeout: duration("request-timeout", default.request_timeout)?,
        site_timeout: duration("site-timeout", default.site_timeout)?,
        minimum_host_spacing: duration("minimum-host-spacing", default.minimum_host_spacing)?,
        maximum_response_bytes: size("maximum-response-bytes", default.maximum_response_bytes)?,
        maximum_redirects: size("maximum-redirects", default.maximum_redirects)?,
        robots_success_ttl: duration("robots-success-ttl", default.robots_success_ttl)?,
        robots_failure_ttl: duration("robots-failure-ttl", default.robots_failure_ttl)?,
        sitemap_maximum_depth: size("sitemap-maximum-depth", default.sitemap_maximum_depth)?,
        sitemap_maximum_documents: size("sitemap-maximum-documents", default.sitemap_maximum_documents)?,
        sitemap_maximum_urls: size("sitemap-maximum-urls", default.sitemap_maximum_urls)?,
        sitemap_maximum_total_bytes: size("sitemap-maximum-total-bytes", default.sitemap_maximum_total_bytes)?,
    })
}

fn crawl(properties: &Properties) -> Result<CrawlSchedule, SettingsError> {
    let invalid = |setting| move |error: finds_domain::Invalid| SettingsError::new(setting, error.0);
    let dispatch_limit = properties.number("finds.crawl.dispatch-limit", "", 100)?;
    require((1..=1000).contains(&dispatch_limit), "finds.crawl.dispatch-limit", "must be between 1 and 1000")?;
    let concurrency = properties.number("finds.crawl.global-concurrency", "", 3)?;
    require(
        (1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&concurrency),
        "finds.crawl.global-concurrency",
        "must be positive",
    )?;
    let delays = properties.durations("finds.crawl.retry-delays", &[5 * MINUTE, 30 * MINUTE, 2 * HOUR, 6 * HOUR])?;
    let host = properties.text("hostname", "HOSTNAME").unwrap_or("local");
    let policy = CrawlPolicy {
        retry: RetryPolicy::new(delays).map_err(invalid("finds.crawl.retry-delays"))?,
        close: ClosePolicy::new(properties.number("finds.crawl.close-after-misses", "", 2)?)
            .map_err(invalid("finds.crawl.close-after-misses"))?,
        lease_owner: properties.text("finds.crawl.lease-owner", "FINDS_LEASE_OWNER").unwrap_or(host).to_owned(),
        lease_ttl: properties.interval("finds.crawl.lease-duration", 10 * MINUTE)?,
    };
    let success_interval = properties.duration("finds.crawl.success-interval", 6 * HOUR)?;
    Ok(CrawlSchedule {
        scan_interval: properties.interval("finds.crawl.scan-interval", 15 * MINUTE)?,
        dispatch_limit,
        concurrency,
        policy: policy.validated().map_err(invalid("finds.crawl.lease-owner"))?,
        default_site_settings: CrawlSettings::new(success_interval, true)
            .map_err(invalid("finds.crawl.success-interval"))?,
    })
}
