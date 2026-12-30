use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use finds_application::ports::{IdentityHashPurpose, IdentityHashes, InitialRolePolicy};
use finds_domain::identity::{EmailAddress, UserRole};

use super::support::variables;
use crate::settings::{ProviderSettings, Settings, SettingsError};

fn load(assignments: &[&str]) -> Result<Settings, SettingsError> {
    Settings::load(&variables(assignments.iter().copied()))
}

fn production(changes: &[&str]) -> Result<Settings, SettingsError> {
    let key = STANDARD.encode([7; 32]);
    let base = [
        "FINDS_MAIL_SMTP_ENABLED=true".to_owned(),
        "FINDS_MAIL_SMTP_HOST=smtp.example.test".to_owned(),
        format!("FINDS_MAIL_ENCRYPTION_KEY={key}"),
        "FINDS_WEBAUTHN_RP_ID=finds.team".to_owned(),
        "FINDS_WEBAUTHN_ORIGINS=https://finds.team".to_owned(),
        format!("FINDS_SECURITY_HASH_KEYS_1={key}"),
    ];
    Settings::load(&variables(base.iter().map(String::as_str).chain(changes.iter().copied())))
}

const DEVELOPMENT: [&str; 2] = ["FINDS_ENV=development", "FINDS_MAIL_RECORDING=true"];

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
        "FINDS_CONTACT_URL=mailto:operator@example.com",
        "FINDS_CRAWL_SCAN_INTERVAL=0s",
        "FINDS_CRAWL_DISPATCH_LIMIT=1001",
        "FINDS_CRAWL_GLOBAL_CONCURRENCY=0",
        "FINDS_CRAWL_CLOSE_AFTER_MISSES=0",
        "FINDS_CRAWL_RETRY_DELAYS=5m,1m",
        "FINDS_CRAWL_LEASE_DURATION=0s",
        "FINDS_GRAPHQL_MAXIMUM_REQUEST_BYTES=100",
        "FINDS_PORT=65536",
        "FINDS_DB_URL=mysql://localhost/finds",
        "FINDS_DB_URL=jdbc:postgresql://localhost/finds",
    ] {
        assert!(production(&[invalid]).is_err(), "{invalid}");
    }
}

#[test]
fn recording_mail_requires_an_exclusive_development_environment() {
    for environment in ["production", "", "staging", "dev", "development,production"] {
        assert!(load(&[&format!("FINDS_ENV={environment}"), DEVELOPMENT[1]]).is_err(), "{environment}");
    }
    let with_smtp = [DEVELOPMENT[0], DEVELOPMENT[1], "FINDS_MAIL_SMTP_ENABLED=true", "FINDS_MAIL_SMTP_HOST=x"];
    assert!(load(&with_smtp).is_err());
    assert!(matches!(load(&DEVELOPMENT).unwrap().mail.providers, ProviderSettings::Discard));
}

async fn start_mail(changes: &[&str]) -> Result<(), crate::StartError> {
    crate::delivery::transport(&production(changes)?.mail).await?;
    Ok(())
}

#[tokio::test]
async fn production_mail_settings_fail_closed() {
    assert!(production(&["FINDS_MAIL_ACTIVE_KEY_VERSION=2", "FINDS_MAIL_RETAINED_KEYS_1="]).is_ok());
    let key = STANDARD.encode([9; 32]);
    let retained = format!("FINDS_MAIL_RETAINED_KEYS_1={key}");
    assert!(production(&["FINDS_MAIL_ACTIVE_KEY_VERSION=2", &retained]).is_ok());
    assert!(production(&[&retained]).is_err());
    for invalid in [
        "FINDS_MAIL_SMTP_ENABLED=false",
        "FINDS_MAIL_ENCRYPTION_KEY=",
        "FINDS_MAIL_ENCRYPTION_KEY=private-secret-value",
        "FINDS_MAIL_ACTIVE_KEY_VERSION=0",
        "FINDS_MAIL_SENDER=bad-address",
        "FINDS_MAIL_SMTP_PORT=0",
        "FINDS_MAIL_SMTP_HOST=",
        "FINDS_MAIL_SMTP_TLS=OPTIONAL",
        "FINDS_MAIL_RETRY_MAX_ATTEMPTS=0",
        "FINDS_MAIL_RETRY_MAX_ATTEMPTS=1000",
        "FINDS_MAIL_RETRY_INITIAL_DELAY=-1s",
        "FINDS_MAIL_RETRY_MAXIMUM_DELAY=0s",
        "FINDS_MAIL_RETRY_JITTER_RATIO=2",
        "FINDS_MAIL_SCAN_INTERVAL=0s",
        "FINDS_MAIL_DISPATCH_BATCH_SIZE=0",
        "FINDS_MAIL_DISPATCH_SEND_TIMEOUT=0s",
        "FINDS_MAIL_DISPATCH_LEASE_DURATION=1s",
        "FINDS_MAIL_DISPATCH_MAX_ATTEMPTS=0",
        "FINDS_MAIL_SMTP_USERNAME=only-user",
        "FINDS_MAIL_SES_ENABLED=true",
    ] {
        let error = start_mail(&[invalid]).await.err().unwrap_or_else(|| panic!("{invalid} was accepted"));
        assert!(!error.to_string().contains("private-secret-value"));
    }
    let same_priority =
        ["FINDS_MAIL_SES_ENABLED=true", "FINDS_MAIL_SES_REGION=eu-west-1", "FINDS_MAIL_SES_PRIORITY=100"];
    assert!(production(&same_priority).is_err());
    assert!(production(&same_priority[..2]).is_ok());
}

#[test]
fn production_requires_separate_database_roles() {
    let error = production(&["FINDS_MIGRATION_DB_USER=finds_app"]).err().unwrap();
    assert!(error.to_string().contains("distinct migration and runtime database usernames"));
}

#[test]
fn production_requires_explicit_https_origins_within_the_relying_party() {
    let origin = |value: &str| production(&[&format!("FINDS_WEBAUTHN_ORIGINS={value}")]);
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
        assert!(production(&[&format!("FINDS_WEBAUTHN_RP_ID={id}")]).is_err(), "{id}");
    }
}

#[test]
fn only_an_explicit_development_environment_relaxes_security() {
    for missing in ["FINDS_WEBAUTHN_RP_ID=", "FINDS_SECURITY_HASH_KEYS_1="] {
        assert!(production(&[missing]).is_err(), "{missing}");
    }
    for unknown in ["dev", "staging", "Production"] {
        assert!(production(&[&format!("FINDS_ENV={unknown}")]).is_err(), "{unknown}");
    }
    let insecure = [DEVELOPMENT[0], DEVELOPMENT[1], "FINDS_WEBAUTHN_ORIGINS=http://localhost:8080"];
    assert!(load(&insecure).is_err());
}

#[test]
fn administrators_are_matched_by_exact_normalized_address() {
    let settings = production(&["FINDS_INITIAL_ADMIN_EMAILS=Admin@Example.test"]).unwrap();
    let is_admin = |email: &str| {
        settings.security.administrators.roles_for(&EmailAddress::new(email).unwrap()).contains(&UserRole::Admin)
    };
    assert!(is_admin("admin@EXAMPLE.test"));
    for other in ["other@example.test", "admin+tag@example.test", "admin@sub.example.test", "ad.min@example.test"] {
        assert!(!is_admin(other), "{other}");
    }
    assert!(production(&["FINDS_INITIAL_ADMIN_EMAILS=*@example.test"]).is_err());
}

#[test]
fn hashes_separate_purposes_and_survive_key_rotation() {
    use IdentityHashPurpose::*;
    let rotated_key = format!("FINDS_SECURITY_HASH_KEYS_2={}", STANDARD.encode([22; 32]));
    let old = production(&[]).unwrap().security.hashes;
    let rotated = production(&["FINDS_IDENTITY_HASH_VERSION=2", &rotated_key]).unwrap().security.hashes;
    let code = old.hash(EnrollmentOtp, "ab", "c");
    assert!(rotated.matches(&code, EnrollmentOtp, "ab", "c"));
    assert!(!rotated.matches(&code, RecoveryOtp, "ab", "c"));
    assert!(!rotated.matches(&code, EnrollmentOtp, "a", "bc"));
    assert!(!rotated.matches(&code, EnrollmentOtp, "ab", "d"));
    assert_eq!(rotated.hash(RecoveryCode, "account", "code").pepper_version, 2);
    let scope = |hashes: &dyn IdentityHashes| hashes.hash(CommandScope, "scope", "email").bytes;
    assert_eq!(scope(&old), scope(&rotated));
    for invalid in [
        "FINDS_IDENTITY_HASH_VERSION=2",
        "FINDS_IDENTITY_HASH_VERSION=0",
        "FINDS_SECURITY_HASH_KEYS_1=c2hvcnQ=",
        "FINDS_SECURITY_HASH_KEYS_1=?",
    ] {
        assert!(production(&[invalid]).is_err(), "{invalid}");
    }
}
