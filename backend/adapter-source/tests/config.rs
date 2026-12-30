use std::sync::Arc;
use std::time::Duration;

use adapter_source::{SourceConfig, Sources};
use finds_application::testing::ManualClock;
use finds_domain::time::Instant;

const DAY: Duration = Duration::from_secs(86_400);
const MIB: usize = 1024 * 1024;

fn rejection(change: impl FnOnce(&mut SourceConfig)) -> Option<String> {
    let mut config = SourceConfig::default();
    change(&mut config);
    Sources::new(config, Arc::new(ManualClock::new(Instant::MIN))).err().map(|error| error.to_string())
}

#[test]
fn defaults_are_the_production_settings() {
    let config = SourceConfig::default();
    assert_eq!((config.user_agent_product.as_str(), config.robots_product_token.as_str()), ("finds.team", "findsteam"));
    assert_eq!(config.contact_url.as_str(), "https://finds.team/contact");
    let seconds = [config.connect_timeout, config.request_timeout, config.site_timeout].map(|t| t.as_secs());
    assert_eq!(seconds, [5, 20, 60]);
    assert_eq!(config.minimum_host_spacing, Duration::from_millis(500));
    assert_eq!((config.maximum_response_bytes, config.maximum_redirects), (5_242_880, 5));
    assert_eq!((config.robots_success_ttl, config.robots_failure_ttl), (DAY, Duration::from_secs(300)));
    assert_eq!((config.sitemap_maximum_depth, config.sitemap_maximum_documents), (4, 100));
    assert_eq!((config.sitemap_maximum_urls, config.sitemap_maximum_total_bytes), (50_000, 20_971_520));
    assert_eq!(rejection(|_| {}), None);
}

#[test]
fn durations_must_be_positive_and_bounded() {
    for (name, field) in [
        ("Connect timeout", (|c| &mut c.connect_timeout) as fn(&mut SourceConfig) -> &mut Duration),
        ("Request timeout", |c| &mut c.request_timeout),
        ("Site timeout", |c| &mut c.site_timeout),
        ("Minimum host spacing", |c| &mut c.minimum_host_spacing),
        ("Robots success TTL", |c| &mut c.robots_success_ttl),
        ("Robots unavailable TTL", |c| &mut c.robots_failure_ttl),
    ] {
        for invalid in [Duration::ZERO, 8 * DAY] {
            let message = rejection(|config| *field(config) = invalid).unwrap();
            assert!(message.starts_with(name), "{message}");
        }
    }
}

#[test]
fn numeric_limits_and_identities_are_bounded() {
    for (name, change) in [
        ("robots.txt response limit", (|c| c.maximum_response_bytes = 0) as fn(&mut SourceConfig)),
        ("Response byte limit", |c| c.maximum_response_bytes = 50 * MIB + 1),
        ("Redirect limit", |c| c.maximum_redirects = 11),
        ("Sitemap depth", |c| c.sitemap_maximum_depth = 0),
        ("Sitemap document", |c| c.sitemap_maximum_documents = 1001),
        ("Sitemap URL", |c| c.sitemap_maximum_urls = 1_000_001),
        ("Sitemap total byte", |c| c.sitemap_maximum_total_bytes = 200 * MIB + 1),
        ("Source product", |c| c.user_agent_product = "finds team".into()),
        ("Robots product", |c| c.robots_product_token = "finds.team".into()),
    ] {
        let message = rejection(change).unwrap();
        assert!(message.starts_with(name), "{message}");
    }
}
