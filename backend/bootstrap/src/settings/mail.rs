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

use super::{HOUR, MINUTE, Mode, SECOND, SettingsError, Variables, require};

const ENCRYPTION_KEY: &str = "FINDS_MAIL_ENCRYPTION_KEY";
const RETAINED_KEYS: &str = "FINDS_MAIL_RETAINED_KEYS";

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
    Discard,
    Deliver { smtp: Option<(i32, SmtpConfig)>, ses: Option<(i32, SesSettings)> },
}

pub struct SesSettings {
    pub region: String,
    pub configuration_set: Option<String>,
}

impl MailSettings {
    pub(super) fn load(variables: &Variables, mode: Mode) -> Result<Self, SettingsError> {
        let address = variables.text("FINDS_MAIL_SENDER").unwrap_or("verify@finds.team");
        let name = variables.text("FINDS_MAIL_SENDER_NAME").unwrap_or("finds.team");
        let providers = providers(variables, mode)?;
        let scan_interval = variables.duration("FINDS_MAIL_SCAN_INTERVAL", 5 * SECOND)?;
        require(
            (Duration::from_millis(100)..=HOUR).contains(&scan_interval),
            "FINDS_MAIL_SCAN_INTERVAL",
            "must be between 100ms and 1h",
        )?;
        Ok(Self {
            sender: Mailbox::new(address, Some(name.to_owned()))
                .map_err(|error| SettingsError::new("FINDS_MAIL_SENDER", error.0))?,
            crypto: Arc::new(crypto(variables, matches!(providers, ProviderSettings::Discard))?),
            providers,
            retry: retry(variables)?,
            dispatch: dispatch(variables)?,
            scan_interval,
        })
    }
}

fn providers(variables: &Variables, mode: Mode) -> Result<ProviderSettings, SettingsError> {
    const RECORDING: &str = "FINDS_MAIL_RECORDING";
    let smtp = variables
        .flag("FINDS_MAIL_SMTP_ENABLED")?
        .then(|| Ok((variables.number("FINDS_MAIL_SMTP_PRIORITY", 100)?, smtp(variables)?)))
        .transpose()?;
    let ses = variables
        .flag("FINDS_MAIL_SES_ENABLED")?
        .then(|| Ok((variables.number("FINDS_MAIL_SES_PRIORITY", 50)?, ses(variables)?)))
        .transpose()?;
    if variables.flag(RECORDING)? {
        let exclusive = mode == Mode::Development && smtp.is_none() && ses.is_none();
        require(exclusive, RECORDING, "requires FINDS_ENV=development and no other mail transport")?;
        return Ok(ProviderSettings::Discard);
    }
    require(smtp.is_some() || ses.is_some(), "FINDS_MAIL", "A production mail transport must be enabled")?;
    if let (Some((smtp, _)), Some((ses, _))) = (&smtp, &ses) {
        require(smtp != ses, "FINDS_MAIL_SMTP_PRIORITY", "Mail provider priorities must differ")?;
    }
    Ok(ProviderSettings::Deliver { smtp, ses })
}

fn smtp(variables: &Variables) -> Result<SmtpConfig, SettingsError> {
    let username = variables.text("FINDS_MAIL_SMTP_USERNAME");
    let password = variables.text("FINDS_MAIL_SMTP_PASSWORD");
    require(
        username.is_some() == password.is_some(),
        "FINDS_MAIL_SMTP_USERNAME",
        "requires both a username and a password",
    )?;
    let host = variables.text("FINDS_MAIL_SMTP_HOST");
    Ok(SmtpConfig {
        host: host.ok_or(SettingsError::new("FINDS_MAIL_SMTP_HOST", "is required"))?.to_owned(),
        port: variables.number("FINDS_MAIL_SMTP_PORT", 587)?,
        tls: variables.parsed("FINDS_MAIL_SMTP_TLS", SmtpTls::Starttls, |value| {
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
        connect_timeout: variables.interval("FINDS_MAIL_SMTP_CONNECT_TIMEOUT", 5 * SECOND)?,
        read_timeout: variables.interval("FINDS_MAIL_SMTP_READ_TIMEOUT", 10 * SECOND)?,
    })
}

fn ses(variables: &Variables) -> Result<SesSettings, SettingsError> {
    let region = variables.text("FINDS_MAIL_SES_REGION");
    Ok(SesSettings {
        region: region.ok_or(SettingsError::new("FINDS_MAIL_SES_REGION", "is required"))?.to_owned(),
        configuration_set: variables.text("FINDS_MAIL_SES_CONFIGURATION_SET").map(str::to_owned),
    })
}

fn crypto(variables: &Variables, discards: bool) -> Result<AesGcmMailPayloadCrypto, SettingsError> {
    let active = variables.number("FINDS_MAIL_ACTIVE_KEY_VERSION", 1)?;
    let mut keys = BTreeMap::new();
    for (version, encoded) in variables.versioned(RETAINED_KEYS)? {
        keys.insert(version, decode_key(encoded, RETAINED_KEYS)?);
    }
    require(!keys.contains_key(&active), RETAINED_KEYS, "must not contain the active key version")?;
    let key = match variables.text(ENCRYPTION_KEY) {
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
        .map_err(|error| SettingsError::new("FINDS_MAIL_ACTIVE_KEY_VERSION", error.0))
}

fn decode_key(encoded: &str, setting: &str) -> Result<Zeroizing<[u8; 32]>, SettingsError> {
    let invalid = || SettingsError::new(setting, "must be 32 bytes in Base64");
    let bytes = Zeroizing::new(STANDARD.decode(encoded.trim()).map_err(|_| invalid())?);
    bytes.as_slice().try_into().map(Zeroizing::new).map_err(|_| invalid())
}

fn retry(variables: &Variables) -> Result<RetryPolicy, SettingsError> {
    let attempts = variables.number("FINDS_MAIL_RETRY_MAX_ATTEMPTS", 3)?;
    require((1..=10).contains(&attempts), "FINDS_MAIL_RETRY_MAX_ATTEMPTS", "must be between 1 and 10")?;
    let maximum = variables.duration("FINDS_MAIL_RETRY_MAXIMUM_DELAY", SECOND)?;
    require(maximum <= MINUTE, "FINDS_MAIL_RETRY_MAXIMUM_DELAY", "must not exceed 1m")?;
    let initial = variables.duration("FINDS_MAIL_RETRY_INITIAL_DELAY", Duration::from_millis(100))?;
    let jitter = variables.number("FINDS_MAIL_RETRY_JITTER_RATIO", 0.2)?;
    RetryPolicy::new(attempts, initial, maximum, jitter)
        .map_err(|error| SettingsError::new("FINDS_MAIL_RETRY", error.0))
}

fn dispatch(variables: &Variables) -> Result<DispatchPolicy, SettingsError> {
    let default = DispatchSettings::default();
    let host = variables.text("HOSTNAME").unwrap_or("local");
    let owner = variables.text("FINDS_MAIL_LEASE_OWNER");
    DispatchPolicy::new(DispatchSettings {
        owner: owner.map_or_else(|| format!("{host}-mail"), str::to_owned),
        batch_size: variables.number("FINDS_MAIL_DISPATCH_BATCH_SIZE", default.batch_size)?,
        lease_duration: variables.duration("FINDS_MAIL_DISPATCH_LEASE_DURATION", default.lease_duration)?,
        send_timeout: variables.duration("FINDS_MAIL_DISPATCH_SEND_TIMEOUT", default.send_timeout)?,
        max_attempts: variables.number("FINDS_MAIL_DISPATCH_MAX_ATTEMPTS", default.max_attempts)?,
        retry_delays: variables.durations("FINDS_MAIL_DISPATCH_RETRY_DELAYS", &default.retry_delays)?,
    })
    .map_err(|error| SettingsError::new("FINDS_MAIL_DISPATCH", error.0))
}
