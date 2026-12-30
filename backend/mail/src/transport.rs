use std::fmt;

use async_trait::async_trait;
use tokio::time::Instant;
use uuid::Uuid;

use crate::types::valid_header_value;
use crate::{MailMessage, MailProvider};

/// Non-sensitive delivery metadata. `purpose` is an operation name, never message content.
#[derive(Clone, Debug)]
pub struct DeliveryContext {
    pub attempt: u32,
    pub purpose: Option<String>,
    pub correlation_id: Option<Uuid>,
    pub deadline: Option<Instant>,
}

impl Default for DeliveryContext {
    fn default() -> Self {
        Self { attempt: 1, purpose: None, correlation_id: None, deadline: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MailFailure {
    Authentication,
    InvalidMessage,
    InvalidRecipient,
    Throttled,
    ServiceUnavailable,
    Network,
    Timeout,
    Unknown,
}

impl MailFailure {
    pub fn name(self) -> &'static str {
        match self {
            Self::Authentication => "AUTHENTICATION",
            Self::InvalidMessage => "INVALID_MESSAGE",
            Self::InvalidRecipient => "INVALID_RECIPIENT",
            Self::Throttled => "THROTTLED",
            Self::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Self::Network => "NETWORK",
            Self::Timeout => "TIMEOUT",
            Self::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum DeliveryResult {
    Accepted {
        provider: MailProvider,
        message_id: String,
    },
    /// The provider definitely did not accept the message.
    Rejected {
        provider: MailProvider,
        failure: MailFailure,
        retryable: bool,
    },
    /// The provider may have accepted the message, so sending it again could duplicate it.
    Indeterminate {
        provider: MailProvider,
        failure: MailFailure,
    },
}

impl DeliveryResult {
    /// Classifies a provider receipt; an unusable receipt leaves acceptance indeterminate.
    pub fn from_receipt(provider: MailProvider, receipt: Option<&str>) -> Self {
        match receipt.filter(|receipt| valid_header_value(receipt)) {
            Some(receipt) => Self::Accepted { provider, message_id: receipt.to_owned() },
            None => Self::Indeterminate { provider, failure: MailFailure::Unknown },
        }
    }

    pub fn provider(&self) -> &MailProvider {
        match self {
            Self::Accepted { provider, .. }
            | Self::Rejected { provider, .. }
            | Self::Indeterminate { provider, .. } => provider,
        }
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Rejected { retryable: true, .. })
    }
}

impl fmt::Debug for DeliveryResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Accepted { provider, .. } => write!(f, "Accepted({provider}, <redacted>)"),
            Self::Rejected { provider, failure, retryable } => {
                write!(f, "Rejected({provider}, {failure:?}, retryable={retryable})")
            }
            Self::Indeterminate { provider, failure } => write!(f, "Indeterminate({provider}, {failure:?})"),
        }
    }
}

/// Sends one message. Implementations classify their own failures; dropping the future cancels the
/// attempt, after which acceptance is unknown.
#[async_trait]
pub trait MailTransport: Send + Sync {
    fn provider(&self) -> MailProvider;

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult;
}

/// Refuses to start an attempt after the context's deadline. Place inside each provider's
/// [`crate::RetryTransport`] so every retry and fallback is checked.
pub struct ExpiringTransport<T>(pub T);

#[async_trait]
impl<T: MailTransport> MailTransport for ExpiringTransport<T> {
    fn provider(&self) -> MailProvider {
        self.0.provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        if context.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return DeliveryResult::Rejected {
                provider: self.provider(),
                failure: MailFailure::Timeout,
                retryable: false,
            };
        }
        self.0.send(message, context).await
    }
}

#[async_trait]
impl<T: MailTransport + ?Sized> MailTransport for Box<T> {
    fn provider(&self) -> MailProvider {
        (**self).provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        (**self).send(message, context).await
    }
}

#[async_trait]
impl<T: MailTransport + ?Sized> MailTransport for std::sync::Arc<T> {
    fn provider(&self) -> MailProvider {
        (**self).provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        (**self).send(message, context).await
    }
}
