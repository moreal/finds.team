use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;

use crate::{DeliveryContext, DeliveryResult, MailMessage, MailMessageId, MailProvider, MailTransport};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MailResultClass {
    Accepted,
    RetryableRejected,
    PermanentRejected,
    Indeterminate,
}

impl MailResultClass {
    pub fn name(self) -> &'static str {
        match self {
            Self::Accepted => "ACCEPTED",
            Self::RetryableRejected => "RETRYABLE_REJECTED",
            Self::PermanentRejected => "PERMANENT_REJECTED",
            Self::Indeterminate => "INDETERMINATE",
        }
    }
}

#[derive(Clone, Debug)]
pub struct MailAttempt {
    pub message_id: MailMessageId,
    pub provider: MailProvider,
    pub result: MailResultClass,
    pub latency: Duration,
    pub context: DeliveryContext,
}

/// Receives metrics and trace data for each attempt; never recipients, content or receipts.
pub trait MailObserver: Send + Sync {
    fn observe(&self, attempt: &MailAttempt);
}

/// Place inside the provider's [`crate::RetryTransport`] to observe each attempt independently.
pub struct ObservedTransport<T, O> {
    child: T,
    observer: O,
}

impl<T, O> ObservedTransport<T, O> {
    pub fn new(child: T, observer: O) -> Self {
        Self { child, observer }
    }
}

#[async_trait]
impl<T: MailTransport, O: MailObserver> MailTransport for ObservedTransport<T, O> {
    fn provider(&self) -> MailProvider {
        self.child.provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        let started = Instant::now();
        let result = self.child.send(message, context).await;
        self.observer.observe(&MailAttempt {
            message_id: message.id,
            provider: result.provider().clone(),
            result: match &result {
                DeliveryResult::Accepted { .. } => MailResultClass::Accepted,
                DeliveryResult::Indeterminate { .. } => MailResultClass::Indeterminate,
                DeliveryResult::Rejected { retryable: true, .. } => MailResultClass::RetryableRejected,
                DeliveryResult::Rejected { .. } => MailResultClass::PermanentRejected,
            },
            latency: started.elapsed(),
            context: context.clone(),
        });
        result
    }
}
