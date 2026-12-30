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

use super::{MINUTE, Mode, SECOND, SettingsError, Variables, require};
use crate::crypto::VersionedHashes;
use crate::webauthn::RelyingParty;

const RP_ID: &str = "FINDS_WEBAUTHN_RP_ID";
const ORIGINS: &str = "FINDS_WEBAUTHN_ORIGINS";
const HASH_KEYS: &str = "FINDS_SECURITY_HASH_KEYS";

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
    pub(super) fn load(variables: &Variables, mode: Mode) -> Result<Self, SettingsError> {
        Ok(Self {
            relying_party: relying_party(variables, mode)?,
            administrators: administrators(variables)?,
            hashes: hashes(variables, mode)?,
            trusted_proxies: trusted_proxies(variables)?,
            cleanup_interval: variables.interval("FINDS_SECURITY_CLEANUP_INTERVAL", MINUTE)?,
            rate_cleanup_interval: variables.interval("FINDS_SECURITY_RATE_CLEANUP_INTERVAL", 10 * SECOND)?,
        })
    }
}

fn relying_party(variables: &Variables, mode: Mode) -> Result<RelyingParty, SettingsError> {
    let local_default = |value| if mode == Mode::Development { value } else { "" };
    let id = variables.text(RP_ID).unwrap_or(local_default("localhost"));
    let registrable = is_host_name(id) && id.contains('.') && id.bytes().any(|byte| byte.is_ascii_lowercase());
    require(registrable || mode == Mode::Development && id == "localhost", RP_ID, "Invalid WebAuthn RP ID")?;
    let mut origins = variables.list(ORIGINS);
    if origins.is_empty() && mode == Mode::Development {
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

fn administrators(variables: &Variables) -> Result<AdministratorAllowlist, SettingsError> {
    const NAME: &str = "FINDS_INITIAL_ADMIN_EMAILS";
    let emails = variables.list(NAME).into_iter().map(|email| {
        require(!email.contains('*'), NAME, "Administrator allowlist requires exact addresses")?;
        EmailAddress::new(email).map_err(|_| SettingsError::new(NAME, "contains an invalid address"))
    });
    Ok(AdministratorAllowlist::new(emails.collect::<Result<Vec<_>, _>>()?))
}

fn hashes(variables: &Variables, mode: Mode) -> Result<VersionedHashes, SettingsError> {
    let active = variables.number("FINDS_IDENTITY_HASH_VERSION", 1)?;
    let command_scope = variables.number("FINDS_SECURITY_COMMAND_SCOPE_HASH_VERSION", 1)?;
    let mut keys = BTreeMap::new();
    for (version, encoded) in variables.versioned(HASH_KEYS)? {
        let key = STANDARD.decode(encoded).map_err(|_| SettingsError::new(HASH_KEYS, "Invalid identity hash key"))?;
        keys.insert(version, Zeroizing::new(key));
    }
    if keys.is_empty() && mode == Mode::Development {
        let mut key = Zeroizing::new(vec![0; 32]);
        rand::rng().fill(key.as_mut_slice());
        keys.insert(active, key);
    }
    VersionedHashes::new(active, command_scope, keys).map_err(|error| SettingsError::new(HASH_KEYS, error.0))
}

fn trusted_proxies(variables: &Variables) -> Result<Vec<IpNet>, SettingsError> {
    const NAME: &str = "FINDS_TRUSTED_PROXY_CIDRS";
    let network = |value: &str| value.parse().ok().or_else(|| value.parse::<IpAddr>().ok().map(IpNet::from));
    let cidrs = variables.list(NAME).into_iter();
    cidrs.map(|value| network(value).ok_or(SettingsError::new(NAME, "contains an invalid network"))).collect()
}
