mod mail;
mod security;
mod variables;

use std::time::Duration;

use adapter_persistence::PgConnectOptions;
use adapter_source::SourceConfig;
use finds_application::crawl::CrawlPolicy;
use finds_domain::career::{CrawlSettings, SiteUrl};
use finds_domain::crawl::{ClosePolicy, RetryPolicy};

pub use mail::{MailSettings, ProviderSettings};
pub use security::SecuritySettings;
pub use variables::{SettingsError, Variables};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Production,
    Development,
}

fn mode(variables: &Variables) -> Result<Mode, SettingsError> {
    variables.parsed("FINDS_ENV", Mode::Production, |value| match value {
        "production" => Some(Mode::Production),
        "development" => Some(Mode::Development),
        _ => None,
    })
}

fn require(condition: bool, setting: &str, problem: &'static str) -> Result<(), SettingsError> {
    if condition { Ok(()) } else { Err(SettingsError::new(setting, problem)) }
}

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

impl Settings {
    pub fn load(variables: &Variables) -> Result<Self, SettingsError> {
        let mode = mode(variables)?;
        let (runtime_database, migration_database) = databases(variables, mode)?;
        let graphql_maximum_bytes = variables.number("FINDS_GRAPHQL_MAXIMUM_REQUEST_BYTES", 65_536)?;
        let allowed = (1024..=1_048_576).contains(&graphql_maximum_bytes);
        require(allowed, "FINDS_GRAPHQL_MAXIMUM_REQUEST_BYTES", "must be between 1024 and 1048576")?;
        Ok(Self {
            port: variables.number("FINDS_PORT", 8080)?,
            runtime_database,
            migration_database,
            source: source(variables)?,
            crawl: crawl(variables)?,
            security: SecuritySettings::load(variables, mode)?,
            mail: MailSettings::load(variables, mode)?,
            graphql_maximum_bytes,
            maintenance_interval: variables.interval("FINDS_AUDIT_MAINTENANCE_INTERVAL", MINUTE)?,
        })
    }
}

fn databases(variables: &Variables, mode: Mode) -> Result<(PgConnectOptions, PgConnectOptions), SettingsError> {
    const DEFAULT_URL: &str = "postgresql://localhost:55432/finds_team";
    let url = variables.text("FINDS_DB_URL").unwrap_or(DEFAULT_URL);
    let user = variables.text("FINDS_DB_USER").unwrap_or("finds_app");
    let password = variables.text("FINDS_DB_PASSWORD").unwrap_or("finds");
    let migration_url = variables.text("FINDS_MIGRATION_DB_URL").unwrap_or(url);
    let migration_user = variables.text("FINDS_MIGRATION_DB_USER").unwrap_or("finds_migrator");
    let migration_password = variables.text("FINDS_MIGRATION_DB_PASSWORD").unwrap_or("finds");
    require(
        mode == Mode::Development || user != migration_user,
        "FINDS_MIGRATION_DB_USER",
        "Production requires distinct migration and runtime database usernames",
    )?;
    let options = |setting, url: &str, user, password| {
        let is_postgres = url.starts_with("postgresql://") || url.starts_with("postgres://");
        let options = url.parse::<PgConnectOptions>().ok().filter(|_| is_postgres);
        options
            .map(|options| options.username(user).password(password).application_name("finds.team"))
            .ok_or(SettingsError::new(setting, "must be a PostgreSQL URL"))
    };
    Ok((
        options("FINDS_DB_URL", url, user, password)?,
        options("FINDS_MIGRATION_DB_URL", migration_url, migration_user, migration_password)?,
    ))
}

fn source(variables: &Variables) -> Result<SourceConfig, SettingsError> {
    let default = SourceConfig::default();
    let name = |setting: &str| format!("FINDS_SOURCE_{setting}");
    let size = |setting: &str, default: usize| variables.number(&name(setting), default);
    let duration = |setting: &str, default| variables.duration(&name(setting), default);
    let text = |name: &str, default: String| variables.text(name).map_or(default, str::to_owned);
    Ok(SourceConfig {
        user_agent_product: text("FINDS_USER_AGENT_PRODUCT", default.user_agent_product),
        robots_product_token: text("FINDS_ROBOTS_PRODUCT_TOKEN", default.robots_product_token),
        contact_url: variables.parsed("FINDS_CONTACT_URL", default.contact_url, |value| SiteUrl::parse(value).ok())?,
        connect_timeout: duration("CONNECT_TIMEOUT", default.connect_timeout)?,
        request_timeout: duration("REQUEST_TIMEOUT", default.request_timeout)?,
        site_timeout: duration("SITE_TIMEOUT", default.site_timeout)?,
        minimum_host_spacing: duration("MINIMUM_HOST_SPACING", default.minimum_host_spacing)?,
        maximum_response_bytes: size("MAXIMUM_RESPONSE_BYTES", default.maximum_response_bytes)?,
        maximum_redirects: size("MAXIMUM_REDIRECTS", default.maximum_redirects)?,
        robots_success_ttl: duration("ROBOTS_SUCCESS_TTL", default.robots_success_ttl)?,
        robots_failure_ttl: duration("ROBOTS_FAILURE_TTL", default.robots_failure_ttl)?,
        sitemap_maximum_depth: size("SITEMAP_MAXIMUM_DEPTH", default.sitemap_maximum_depth)?,
        sitemap_maximum_documents: size("SITEMAP_MAXIMUM_DOCUMENTS", default.sitemap_maximum_documents)?,
        sitemap_maximum_urls: size("SITEMAP_MAXIMUM_URLS", default.sitemap_maximum_urls)?,
        sitemap_maximum_total_bytes: size("SITEMAP_MAXIMUM_TOTAL_BYTES", default.sitemap_maximum_total_bytes)?,
    })
}

fn crawl(variables: &Variables) -> Result<CrawlSchedule, SettingsError> {
    let invalid = |setting| move |error: finds_domain::Invalid| SettingsError::new(setting, error.0);
    let dispatch_limit = variables.number("FINDS_CRAWL_DISPATCH_LIMIT", 100)?;
    require((1..=1000).contains(&dispatch_limit), "FINDS_CRAWL_DISPATCH_LIMIT", "must be between 1 and 1000")?;
    let concurrency = variables.number("FINDS_CRAWL_GLOBAL_CONCURRENCY", 3)?;
    require(
        (1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&concurrency),
        "FINDS_CRAWL_GLOBAL_CONCURRENCY",
        "must be positive",
    )?;
    let delays = variables.durations("FINDS_CRAWL_RETRY_DELAYS", &[5 * MINUTE, 30 * MINUTE, 2 * HOUR, 6 * HOUR])?;
    let host = variables.text("HOSTNAME").unwrap_or("local");
    let policy = CrawlPolicy {
        retry: RetryPolicy::new(delays).map_err(invalid("FINDS_CRAWL_RETRY_DELAYS"))?,
        close: ClosePolicy::new(variables.number("FINDS_CRAWL_CLOSE_AFTER_MISSES", 2)?)
            .map_err(invalid("FINDS_CRAWL_CLOSE_AFTER_MISSES"))?,
        lease_owner: variables.text("FINDS_LEASE_OWNER").unwrap_or(host).to_owned(),
        lease_ttl: variables.interval("FINDS_CRAWL_LEASE_DURATION", 10 * MINUTE)?,
    };
    let success_interval = variables.duration("FINDS_CRAWL_SUCCESS_INTERVAL", 6 * HOUR)?;
    Ok(CrawlSchedule {
        scan_interval: variables.interval("FINDS_CRAWL_SCAN_INTERVAL", 15 * MINUTE)?,
        dispatch_limit,
        concurrency,
        policy: policy.validated().map_err(invalid("FINDS_LEASE_OWNER"))?,
        default_site_settings: CrawlSettings::new(success_interval, true)
            .map_err(invalid("FINDS_CRAWL_SUCCESS_INTERVAL"))?,
    })
}
