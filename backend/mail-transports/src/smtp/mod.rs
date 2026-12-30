mod mime;
mod session;
mod tls;

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use mail::{DeliveryContext, DeliveryResult, InvalidMail, MailFailure, MailMessage, MailProvider, MailTransport};

use self::session::Session;
use self::tls::Tls;
use crate::require;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpTls {
    /// Plaintext, only for a trusted local relay.
    None,
    /// Upgrades before authentication and fails when the relay does not offer it.
    Starttls,
    Implicit,
}

/// Used with AUTH LOGIN or PLAIN, and only when the relay advertises AUTH.
#[derive(Clone)]
pub struct SmtpCredentials {
    pub username: String,
    pub password: String,
}

#[derive(Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub tls: SmtpTls,
    pub credentials: Option<SmtpCredentials>,
    pub connect_timeout: Duration,
    /// Bounds the TLS handshake and each read and write.
    pub read_timeout: Duration,
}

impl SmtpConfig {
    fn validate(&self) -> Result<(), InvalidMail> {
        let valid_host = !self.host.is_empty() && !self.host.contains(|c: char| c.is_whitespace() || c.is_control());
        require(valid_host, "Invalid SMTP host")?;
        require(self.port != 0, "Invalid SMTP port")?;
        let valid_username = |username: &str| !username.trim().is_empty() && !username.contains(char::is_control);
        require(
            self.credentials.as_ref().is_none_or(|credentials| valid_username(&credentials.username)),
            "Invalid SMTP username",
        )?;
        let supported = Duration::from_millis(1)..=Duration::from_millis(i32::MAX as u64);
        require(
            [self.connect_timeout, self.read_timeout].iter().all(|timeout| supported.contains(timeout)),
            "SMTP timeouts must be between 1 and 2147483647 milliseconds",
        )
    }
}

impl fmt::Debug for SmtpCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SmtpCredentials(<redacted>)")
    }
}

impl fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SmtpConfig(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Rejected { failure: MailFailure, retryable: bool },
    Indeterminate(MailFailure),
}

impl Failure {
    const UNSUPPORTED: Self = Self::Rejected { failure: MailFailure::Unknown, retryable: false };

    fn refused(code: u16) -> Option<Self> {
        match code {
            400..=499 => Some(Self::Rejected { failure: MailFailure::ServiceUnavailable, retryable: true }),
            500..=599 => Some(Self::Rejected { failure: MailFailure::InvalidMessage, retryable: false }),
            _ => None,
        }
    }

    fn is_disconnected(self) -> bool {
        let (Self::Rejected { failure, .. } | Self::Indeterminate(failure)) = self;
        matches!(failure, MailFailure::Timeout | MailFailure::Network)
    }
}

/// Opens a fresh connection for each message.
pub struct SmtpTransport {
    config: SmtpConfig,
    tls: Option<Tls>,
}

impl SmtpTransport {
    /// Trusts the platform's root certificates.
    pub fn new(config: SmtpConfig) -> Result<Self, InvalidMail> {
        Self::with_extra_roots(config, &[])
    }

    /// Also trusts the given DER certificates, for a relay with a private authority.
    pub fn with_extra_roots(config: SmtpConfig, roots: &[Vec<u8>]) -> Result<Self, InvalidMail> {
        config.validate()?;
        let tls = (config.tls != SmtpTls::None).then(|| Tls::new(&config.host, roots)).transpose()?;
        Ok(Self { config, tls })
    }

    async fn deliver(&self, message: &MailMessage, content: &[u8]) -> Result<(), Failure> {
        let mut session = Session::open(&self.config, self.tls.as_ref()).await?;
        let result = session.transmit(message, content).await;
        if !result.is_err_and(Failure::is_disconnected) {
            session.quit().await;
        }
        result
    }
}

#[async_trait]
impl MailTransport for SmtpTransport {
    fn provider(&self) -> MailProvider {
        MailProvider::unchecked_static("smtp")
    }

    async fn send(&self, message: &MailMessage, _: &DeliveryContext) -> DeliveryResult {
        let provider = self.provider();
        let message_id = format!("<{}@mail.invalid>", message.id);
        let Ok(content) = mime::render(message, &message_id) else {
            return DeliveryResult::Rejected { provider, failure: MailFailure::InvalidMessage, retryable: false };
        };
        match self.deliver(message, &content).await {
            Ok(()) => DeliveryResult::Accepted { provider, message_id },
            Err(Failure::Rejected { failure, retryable }) => DeliveryResult::Rejected { provider, failure, retryable },
            Err(Failure::Indeterminate(failure)) => DeliveryResult::Indeterminate { provider, failure },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SmtpConfig {
        SmtpConfig {
            host: "private.example.test".into(),
            port: 2525,
            tls: SmtpTls::None,
            credentials: Some(SmtpCredentials { username: "private-user".into(), password: "private-secret".into() }),
            connect_timeout: Duration::from_secs(1),
            read_timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn invalid_endpoints_usernames_and_timeouts_are_rejected() {
        let valid = |config| SmtpTransport::new(config).is_ok();
        assert!(valid(config()));
        for host in ["", " ", "smtp\r\nInjected: yes", " smtp.example.test"] {
            assert!(!valid(SmtpConfig { host: host.into(), ..config() }));
        }
        assert!(!valid(SmtpConfig { port: 0, ..config() }));
        for username in ["", " ", "user\n"] {
            let credentials = Some(SmtpCredentials { username: username.into(), password: "secret".into() });
            assert!(!valid(SmtpConfig { credentials, ..config() }));
        }
        let longest = Duration::from_millis(i32::MAX as u64);
        assert!(valid(SmtpConfig { connect_timeout: longest, ..config() }));
        for timeout in [Duration::ZERO, Duration::from_micros(500), longest + Duration::from_millis(1), Duration::MAX] {
            assert!(!valid(SmtpConfig { connect_timeout: timeout, ..config() }));
            assert!(!valid(SmtpConfig { read_timeout: timeout, ..config() }));
        }
    }

    #[test]
    fn diagnostics_redact_the_endpoint_and_credentials() {
        assert!(!format!("{:?} {:?}", config(), config().credentials).contains("private"));
    }
}
