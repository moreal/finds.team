use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use adapter_notification::{DispatchPolicy, DispatchSettings};
use adapter_persistence::AesGcmMailPayloadCrypto;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mail::{Mailbox, RetryPolicy};
use mail_transports::{SmtpConfig, SmtpCredentials, SmtpTls};
use rand::Rng;
use zeroize::Zeroizing;

use super::{HOUR, MINUTE, Profiles, Properties, SECOND, SettingsError, require};

const ENCRYPTION_KEY: &str = "finds.mail.encryption-key";
const RETAINED_KEYS: &str = "finds.mail.retained-keys";

pub struct MailSettings {
    pub sender: Mailbox,
    pub crypto: Arc<AesGcmMailPayloadCrypto>,
    pub providers: ProviderSettings,
    /// Applies to one provider, before falling back to the next.
    pub retry: RetryPolicy,
    pub dispatch: DispatchPolicy,
    pub scan_interval: Duration,
}

pub enum ProviderSettings {
    /// Accepts mail without sending it, for local development.
    Discard,
    Deliver {
        smtp: Option<(i32, SmtpConfig)>,
        ses: Option<(i32, SesSettings)>,
    },
}

pub struct SesSettings {
    pub region: String,
    pub configuration_set: Option<String>,
}

impl MailSettings {
    pub(super) fn load(properties: &Properties, profiles: &Profiles<'_>) -> Result<Self, SettingsError> {
        let address = properties.text("finds.mail.sender", "FINDS_MAIL_SENDER").unwrap_or("verify@finds.team");
        let name = properties.text("finds.mail.sender-name", "FINDS_MAIL_SENDER_NAME").unwrap_or("finds.team");
        let providers = providers(properties, profiles)?;
        let scan_interval = properties.duration("finds.mail.scan-interval", 5 * SECOND)?;
        require(
            (Duration::from_millis(100)..=HOUR).contains(&scan_interval),
            "finds.mail.scan-interval",
            "must be between 100ms and 1h",
        )?;
        Ok(Self {
            sender: Mailbox::new(address, Some(name.to_owned()))
                .map_err(|error| SettingsError::new("finds.mail.sender", error.0))?,
            crypto: Arc::new(crypto(properties, matches!(providers, ProviderSettings::Discard))?),
            providers,
            retry: retry(properties)?,
            dispatch: dispatch(properties)?,
            scan_interval,
        })
    }
}

fn providers(properties: &Properties, profiles: &Profiles<'_>) -> Result<ProviderSettings, SettingsError> {
    const RECORDING: &str = "finds.mail.recording";
    let smtp = properties
        .flag("finds.mail.smtp.enabled", "FINDS_MAIL_SMTP_ENABLED")?
        .then(|| Ok((properties.number("finds.mail.smtp.priority", "", 100)?, smtp(properties)?)))
        .transpose()?;
    let ses = properties
        .flag("finds.mail.ses.enabled", "FINDS_MAIL_SES_ENABLED")?
        .then(|| Ok((properties.number("finds.mail.ses.priority", "", 50)?, ses(properties)?)))
        .transpose()?;
    if properties.flag(RECORDING, "FINDS_MAIL_RECORDING")? {
        let exclusive = profiles.is_development() && smtp.is_none() && ses.is_none();
        require(exclusive, RECORDING, "requires an exclusive explicit dev or test configuration")?;
        return Ok(ProviderSettings::Discard);
    }
    require(smtp.is_some() || ses.is_some(), "finds.mail", "A production mail transport must be enabled")?;
    if let (Some((smtp, _)), Some((ses, _))) = (&smtp, &ses) {
        require(smtp != ses, "finds.mail.smtp.priority", "Mail provider priorities must differ")?;
    }
    Ok(ProviderSettings::Deliver { smtp, ses })
}

fn smtp(properties: &Properties) -> Result<SmtpConfig, SettingsError> {
    let username = properties.text("finds.mail.smtp.username", "FINDS_MAIL_SMTP_USERNAME");
    let password = properties.text("finds.mail.smtp.password", "FINDS_MAIL_SMTP_PASSWORD");
    require(
        username.is_some() == password.is_some(),
        "finds.mail.smtp.username",
        "requires both a username and a password",
    )?;
    let host = properties.text("finds.mail.smtp.host", "FINDS_MAIL_SMTP_HOST");
    Ok(SmtpConfig {
        host: host.ok_or(SettingsError::new("finds.mail.smtp.host", "is required"))?.to_owned(),
        port: properties.number("finds.mail.smtp.port", "FINDS_MAIL_SMTP_PORT", 587)?,
        tls: properties.parsed("finds.mail.smtp.tls", "", SmtpTls::Starttls, |value| {
            match value.to_ascii_uppercase().as_str() {
                "NONE" => Some(SmtpTls::None),
                "STARTTLS" => Some(SmtpTls::Starttls),
                "IMPLICIT" => Some(SmtpTls::Implicit),
                _ => None,
            }
        })?,
        credentials: username
            .zip(password)
            .map(|(username, password)| SmtpCredentials { username: username.into(), password: password.into() }),
        connect_timeout: properties.interval("finds.mail.smtp.connect-timeout", 5 * SECOND)?,
        read_timeout: properties.interval("finds.mail.smtp.read-timeout", 10 * SECOND)?,
    })
}

fn ses(properties: &Properties) -> Result<SesSettings, SettingsError> {
    let region = properties.text("finds.mail.ses.region", "FINDS_MAIL_SES_REGION");
    Ok(SesSettings {
        region: region.ok_or(SettingsError::new("finds.mail.ses.region", "is required"))?.to_owned(),
        configuration_set: properties.text("finds.mail.ses.configuration-set", "").map(str::to_owned),
    })
}

fn crypto(properties: &Properties, discards: bool) -> Result<AesGcmMailPayloadCrypto, SettingsError> {
    let active = properties.number("finds.mail.active-key-version", "FINDS_MAIL_ACTIVE_KEY_VERSION", 1)?;
    let mut keys = BTreeMap::new();
    for (version, encoded) in properties.versioned(RETAINED_KEYS)? {
        keys.insert(version, decode_key(encoded, RETAINED_KEYS)?);
    }
    require(!keys.contains_key(&active), RETAINED_KEYS, "must not contain the active key version")?;
    let key = match properties.text(ENCRYPTION_KEY, "FINDS_MAIL_ENCRYPTION_KEY") {
        Some(encoded) => decode_key(encoded, ENCRYPTION_KEY)?,
        None => {
            require(discards, ENCRYPTION_KEY, "An external 256-bit mail encryption key is required")?;
            let mut key = Zeroizing::new([0; 32]);
            rand::rng().fill(&mut *key);
            key
        }
    };
    keys.insert(active, key);
    AesGcmMailPayloadCrypto::new(active, keys)
        .map_err(|error| SettingsError::new("finds.mail.active-key-version", error.0))
}

fn decode_key(encoded: &str, setting: &str) -> Result<Zeroizing<[u8; 32]>, SettingsError> {
    let invalid = || SettingsError::new(setting, "must be 32 bytes in Base64");
    let bytes = Zeroizing::new(STANDARD.decode(encoded.trim()).map_err(|_| invalid())?);
    bytes.as_slice().try_into().map(Zeroizing::new).map_err(|_| invalid())
}

fn retry(properties: &Properties) -> Result<RetryPolicy, SettingsError> {
    let attempts = properties.number("finds.mail.retry.max-attempts", "", 3)?;
    require((1..=10).contains(&attempts), "finds.mail.retry.max-attempts", "must be between 1 and 10")?;
    let maximum = properties.duration("finds.mail.retry.maximum-delay", SECOND)?;
    require(maximum <= MINUTE, "finds.mail.retry.maximum-delay", "must not exceed 1m")?;
    let initial = properties.duration("finds.mail.retry.initial-delay", Duration::from_millis(100))?;
    let jitter = properties.number("finds.mail.retry.jitter-ratio", "", 0.2)?;
    RetryPolicy::new(attempts, initial, maximum, jitter)
        .map_err(|error| SettingsError::new("finds.mail.retry", error.0))
}

fn dispatch(properties: &Properties) -> Result<DispatchPolicy, SettingsError> {
    let default = DispatchSettings::default();
    let host = properties.text("hostname", "HOSTNAME").unwrap_or("local");
    let owner = properties.text("finds.mail.dispatch.owner", "FINDS_MAIL_LEASE_OWNER");
    DispatchPolicy::new(DispatchSettings {
        owner: owner.map_or_else(|| format!("{host}-mail"), str::to_owned),
        batch_size: properties.number("finds.mail.dispatch.batch-size", "", default.batch_size)?,
        lease_duration: properties.duration("finds.mail.dispatch.lease-duration", default.lease_duration)?,
        send_timeout: properties.duration("finds.mail.dispatch.send-timeout", default.send_timeout)?,
        max_attempts: properties.number("finds.mail.dispatch.max-attempts", "", default.max_attempts)?,
        retry_delays: properties.durations("finds.mail.dispatch.retry-delays", &default.retry_delays)?,
    })
    .map_err(|error| SettingsError::new("finds.mail.dispatch", error.0))
}
