use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use finds_application::ports::{IdentityHashPurpose, IdentityHashes, InitialRolePolicy};
use finds_domain::identity::{EmailAddress, UserRole};

use crate::settings::{Properties, ProviderSettings, Settings, SettingsError};

fn load(arguments: &[&str]) -> Result<Settings, SettingsError> {
    Settings::load(&Properties::new(arguments.iter().map(|argument| argument.to_string()), []).unwrap())
}

fn production(changes: &[&str]) -> Result<Settings, SettingsError> {
    let key = STANDARD.encode([7; 32]);
    let base = [
        "--spring.profiles.active=production".to_owned(),
        "--finds.mail.smtp.enabled=true".to_owned(),
        "--finds.mail.smtp.host=smtp.example.test".to_owned(),
        format!("--finds.mail.encryption-key={key}"),
        "--finds.security.rp-id=finds.team".to_owned(),
        "--finds.security.allowed-origins=https://finds.team".to_owned(),
        format!("--finds.security.hash-keys.1={key}"),
    ];
    let arguments = base.into_iter().chain(changes.iter().map(|change| format!("--{change}")));
    Settings::load(&Properties::new(arguments, []).unwrap())
}

const DEVELOPMENT: [&str; 2] = ["--spring.profiles.active=dev", "--finds.mail.recording=true"];

#[test]
fn development_starts_with_bounded_defaults() {
    let settings = load(&DEVELOPMENT).unwrap();
    assert_eq!(settings.port, 8080);
    assert_eq!(settings.source.user_agent_product, "finds.team");
    assert_eq!(settings.source.minimum_host_spacing, Duration::from_millis(500));
    assert_eq!(settings.source.maximum_response_bytes, 5 * 1024 * 1024);
    assert_eq!((settings.crawl.concurrency, settings.crawl.dispatch_limit), (3, 100));
    assert_eq!(settings.crawl.scan_interval, Duration::from_secs(900));
    assert_eq!(settings.graphql_maximum_bytes, 65_536);
    assert_eq!(settings.security.relying_party.id, "localhost");
    assert_eq!(settings.security.relying_party.origins, ["https://localhost:8443"]);
    assert_eq!(settings.runtime_database.get_username(), "finds_app");
    assert_eq!(settings.migration_database.get_username(), "finds_migrator");
    assert_eq!(settings.runtime_database.get_port(), 55432);
}

#[test]
fn invalid_crawl_source_and_http_settings_are_rejected() {
    for invalid in [
        "finds.source.contact-url=mailto:operator@example.com",
        "finds.crawl.scan-interval=0s",
        "finds.crawl.dispatch-limit=1001",
        "finds.crawl.global-concurrency=0",
        "finds.crawl.close-after-misses=0",
        "finds.crawl.retry-delays=5m,1m",
        "finds.crawl.lease-duration=0s",
        "finds.graphql.maximum-request-bytes=100",
        "server.port=65536",
        "spring.datasource.url=jdbc:mysql://localhost/finds",
    ] {
        assert!(production(&[invalid]).is_err(), "{invalid}");
    }
}

#[test]
fn recording_mail_requires_an_exclusive_local_profile() {
    for profile in ["production", "dev,production", "prod", "dev,prod", "", "staging"] {
        assert!(load(&[&format!("--spring.profiles.active={profile}"), DEVELOPMENT[1]]).is_err(), "{profile}");
    }
    let with_smtp = [DEVELOPMENT[0], DEVELOPMENT[1], "--finds.mail.smtp.enabled=true", "--finds.mail.smtp.host=x"];
    assert!(load(&with_smtp).is_err());
    assert!(matches!(load(&DEVELOPMENT).unwrap().mail.providers, ProviderSettings::Discard));
}

/// Some limits belong to the transports, which are also built before the application starts.
async fn start_mail(changes: &[&str]) -> Result<(), crate::StartError> {
    crate::delivery::transport(&production(changes)?.mail).await?;
    Ok(())
}

#[tokio::test]
async fn production_mail_settings_fail_closed() {
    assert!(production(&["finds.mail.active-key-version=2", "finds.mail.retained-keys.1="]).is_ok());
    let key = STANDARD.encode([9; 32]);
    let retained = format!("finds.mail.retained-keys.1={key}");
    assert!(production(&["finds.mail.active-key-version=2", &retained]).is_ok());
    assert!(production(&[&retained]).is_err());
    for invalid in [
        "finds.mail.smtp.enabled=false",
        "finds.mail.encryption-key=",
        "finds.mail.encryption-key=private-secret-value",
        "finds.mail.active-key-version=0",
        "finds.mail.sender=bad-address",
        "finds.mail.smtp.port=0",
        "finds.mail.smtp.host=",
        "finds.mail.smtp.tls=OPTIONAL",
        "finds.mail.retry.max-attempts=0",
        "finds.mail.retry.max-attempts=1000",
        "finds.mail.retry.initial-delay=-1s",
        "finds.mail.retry.maximum-delay=0s",
        "finds.mail.retry.jitter-ratio=2",
        "finds.mail.scan-interval=0s",
        "finds.mail.dispatch.batch-size=0",
        "finds.mail.dispatch.send-timeout=0s",
        "finds.mail.dispatch.lease-duration=1s",
        "finds.mail.dispatch.max-attempts=0",
        "finds.mail.smtp.username=only-user",
        "finds.mail.ses.enabled=true",
    ] {
        let error = start_mail(&[invalid]).await.err().unwrap_or_else(|| panic!("{invalid} was accepted"));
        assert!(!error.to_string().contains("private-secret-value"));
    }
    let same_priority =
        ["finds.mail.ses.enabled=true", "finds.mail.ses.region=eu-west-1", "finds.mail.ses.priority=100"];
    assert!(production(&same_priority).is_err());
    assert!(production(&same_priority[..2]).is_ok());
}

#[test]
fn production_requires_separate_database_roles() {
    for profile in ["prod", "production", "dev,prod"] {
        let shared = [&*format!("spring.profiles.active={profile}"), "spring.flyway.user=finds_app"];
        let error = production(&shared).err().unwrap();
        assert!(error.to_string().contains("distinct migration and runtime database usernames"));
    }
}

#[test]
fn production_requires_explicit_https_origins_within_the_relying_party() {
    let origin = |value: &str| production(&[&format!("finds.security.allowed-origins={value}")]);
    for invalid in [
        "",
        "http://finds.team",
        "https://evil.example",
        "https://evilfinds.team",
        "https://finds.team/path",
        "https://user@finds.team",
        "https://finds.team?x",
        "https://finds.team#x",
        "https://finds.team:0",
        "https://finds.team:+443",
        "https://finds.team,http://finds.team",
    ] {
        assert!(origin(invalid).is_err(), "{invalid}");
    }
    let origins = origin("https://finds.team:443, https://app.finds.team:8443").unwrap().security.relying_party.origins;
    assert_eq!(origins, ["https://finds.team", "https://app.finds.team:8443"]);
    for id in ["", "https://finds.team", "finds.team:443", "TEAM", "team", "localhost", "127.0.0.1", "finds.team."] {
        assert!(production(&[&format!("finds.security.rp-id={id}")]).is_err(), "{id}");
    }
}

#[test]
fn unknown_profiles_never_relax_security() {
    for profile in ["dev,prod", "dev,staging", "staging", ""] {
        let profile = format!("spring.profiles.active={profile}");
        assert!(production(&[&profile, "finds.security.rp-id="]).is_err(), "{profile}");
        assert!(production(&[&profile, "finds.security.hash-keys.1="]).is_err(), "{profile}");
    }
    let insecure = [DEVELOPMENT[0], DEVELOPMENT[1], "--finds.security.allowed-origins=http://localhost:8080"];
    assert!(load(&insecure).is_err());
}

#[test]
fn administrators_are_matched_by_exact_normalized_address() {
    let settings = production(&["finds.security.admin-emails=Admin@Example.test"]).unwrap();
    let is_admin = |email: &str| {
        settings.security.administrators.roles_for(&EmailAddress::new(email).unwrap()).contains(&UserRole::Admin)
    };
    assert!(is_admin("admin@EXAMPLE.test"));
    for other in ["other@example.test", "admin+tag@example.test", "admin@sub.example.test", "ad.min@example.test"] {
        assert!(!is_admin(other), "{other}");
    }
    assert!(production(&["finds.security.admin-emails=*@example.test"]).is_err());
}

#[test]
fn hashes_separate_purposes_and_survive_key_rotation() {
    use IdentityHashPurpose::*;
    let rotated_key = format!("finds.security.hash-keys.2={}", STANDARD.encode([22; 32]));
    let old = production(&[]).unwrap().security.hashes;
    let rotated = production(&["finds.security.active-hash-version=2", &rotated_key]).unwrap().security.hashes;
    let code = old.hash(EnrollmentOtp, "ab", "c");
    assert!(rotated.matches(&code, EnrollmentOtp, "ab", "c"));
    assert!(!rotated.matches(&code, RecoveryOtp, "ab", "c"));
    assert!(!rotated.matches(&code, EnrollmentOtp, "a", "bc"));
    assert!(!rotated.matches(&code, EnrollmentOtp, "ab", "d"));
    assert_eq!(rotated.hash(RecoveryCode, "account", "code").pepper_version, 2);
    let scope = |hashes: &dyn IdentityHashes| hashes.hash(CommandScope, "scope", "email").bytes;
    assert_eq!(scope(&old), scope(&rotated));
    for invalid in ["active-hash-version=2", "active-hash-version=0", "hash-keys.1=c2hvcnQ=", "hash-keys.1=?"] {
        assert!(production(&[&format!("finds.security.{invalid}")]).is_err(), "{invalid}");
    }
}
