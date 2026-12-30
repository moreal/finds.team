use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use finds_application::identity::AdministratorAllowlist;
use finds_domain::identity::EmailAddress;
use ipnet::IpNet;
use rand::Rng;
use zeroize::Zeroizing;

use super::{MINUTE, Profiles, Properties, SECOND, SettingsError, require};
use crate::crypto::VersionedHashes;
use crate::webauthn::RelyingParty;

const RP_ID: &str = "finds.security.rp-id";
const ORIGINS: &str = "finds.security.allowed-origins";
const HASH_KEYS: &str = "finds.security.hash-keys";

pub struct SecuritySettings {
    pub relying_party: RelyingParty,
    pub administrators: AdministratorAllowlist,
    pub hashes: VersionedHashes,
    /// Proxies whose `X-Forwarded-For` entries are believed.
    pub trusted_proxies: Vec<IpNet>,
    pub cleanup_interval: Duration,
    pub rate_cleanup_interval: Duration,
}

impl SecuritySettings {
    pub(super) fn load(properties: &Properties, profiles: &Profiles<'_>) -> Result<Self, SettingsError> {
        Ok(Self {
            relying_party: relying_party(properties, profiles.is_local())?,
            administrators: administrators(properties)?,
            hashes: hashes(properties, profiles.is_local())?,
            trusted_proxies: trusted_proxies(properties)?,
            cleanup_interval: properties.interval("finds.security.cleanup-interval", MINUTE)?,
            rate_cleanup_interval: properties.interval("finds.security.rate-cleanup-interval", 10 * SECOND)?,
        })
    }
}

fn relying_party(properties: &Properties, local: bool) -> Result<RelyingParty, SettingsError> {
    let local_default = |value| if local { value } else { "" };
    let id = properties.text(RP_ID, "FINDS_WEBAUTHN_RP_ID").unwrap_or(local_default("localhost"));
    let registrable = is_host_name(id) && id.contains('.') && id.bytes().any(|byte| byte.is_ascii_lowercase());
    require(registrable || local && id == "localhost", RP_ID, "Invalid WebAuthn RP ID")?;
    let mut origins = properties.list(ORIGINS, "FINDS_WEBAUTHN_ORIGINS");
    if origins.is_empty() && local {
        origins.push("https://localhost:8443");
    }
    require(!origins.is_empty(), ORIGINS, "Explicit HTTPS WebAuthn origins are required")?;
    let origins = origins.into_iter().map(|origin| {
        serialized_origin(origin, id).ok_or(SettingsError::new(ORIGINS, "Invalid HTTPS WebAuthn origin or RP binding"))
    });
    Ok(RelyingParty { id: id.to_owned(), origins: origins.collect::<Result<_, _>>()? })
}

fn is_host_name(value: &str) -> bool {
    value.len() <= 253
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

/// The origin as a browser reports it, without the default port.
fn serialized_origin(value: &str, rp_id: &str) -> Option<String> {
    let authority = value.strip_prefix("https://")?;
    let (host, port) = authority.split_once(':').unwrap_or((authority, "443"));
    let is_digits = port.bytes().all(|byte| byte.is_ascii_digit());
    let port = port.parse::<u16>().ok().filter(|port| is_digits && *port > 0)?;
    let in_scope = host == rp_id || host.strip_suffix(rp_id).is_some_and(|prefix| prefix.ends_with('.'));
    if !is_host_name(host) || !in_scope {
        return None;
    }
    Some(if port == 443 { format!("https://{host}") } else { format!("https://{host}:{port}") })
}

fn administrators(properties: &Properties) -> Result<AdministratorAllowlist, SettingsError> {
    const NAME: &str = "finds.security.admin-emails";
    let emails = properties.list(NAME, "FINDS_INITIAL_ADMIN_EMAILS").into_iter().map(|email| {
        require(!email.contains('*'), NAME, "Administrator allowlist requires exact addresses")?;
        EmailAddress::new(email).map_err(|_| SettingsError::new(NAME, "contains an invalid address"))
    });
    Ok(AdministratorAllowlist::new(emails.collect::<Result<Vec<_>, _>>()?))
}

fn hashes(properties: &Properties, local: bool) -> Result<VersionedHashes, SettingsError> {
    let active = properties.number("finds.security.active-hash-version", "FINDS_IDENTITY_HASH_VERSION", 1)?;
    let command_scope = properties.number("finds.security.command-scope-hash-version", "", 1)?;
    let mut keys = BTreeMap::new();
    for (version, encoded) in properties.versioned(HASH_KEYS)? {
        let key = STANDARD.decode(encoded).map_err(|_| SettingsError::new(HASH_KEYS, "Invalid identity hash key"))?;
        keys.insert(version, Zeroizing::new(key));
    }
    if keys.is_empty() && local {
        let mut key = Zeroizing::new(vec![0; 32]);
        rand::rng().fill(key.as_mut_slice());
        keys.insert(active, key);
    }
    VersionedHashes::new(active, command_scope, keys).map_err(|error| SettingsError::new(HASH_KEYS, error.0))
}

fn trusted_proxies(properties: &Properties) -> Result<Vec<IpNet>, SettingsError> {
    const NAME: &str = "finds.security.trusted-proxy-cidrs";
    let network = |value: &str| value.parse().ok().or_else(|| value.parse::<IpAddr>().ok().map(IpNet::from));
    let cidrs = properties.list(NAME, "FINDS_TRUSTED_PROXY_CIDRS").into_iter();
    cidrs.map(|value| network(value).ok_or(SettingsError::new(NAME, "contains an invalid network"))).collect()
}
