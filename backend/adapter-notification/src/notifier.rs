use std::sync::Arc;

use async_trait::async_trait;
use finds_application::Result;
use finds_application::ports::{
    Clock, MailPayloadMetadata, Transaction, VerificationCodeNotifier, VerificationDelivery,
};
use finds_domain::Invalid;
use mail::{MailMessageId, Mailbox};

use crate::verification_mail;

pub struct VerificationNotifier {
    pub clock: Arc<dyn Clock>,
}

#[async_trait]
impl VerificationCodeNotifier for VerificationNotifier {
    async fn deliver(&self, transaction: &mut dyn Transaction, delivery: VerificationDelivery<'_>) -> Result<()> {
        Mailbox::new(delivery.recipient.value(), None).map_err(|error| Invalid(error.0))?;
        let now = self.clock.now();
        let metadata = MailPayloadMetadata {
            id: MailMessageId(delivery.id),
            purpose: delivery.purpose,
            expires_at: delivery.expires_at.truncated_to_micros(),
            correlation_id: delivery.correlation_id,
        };
        if metadata.expires_at <= now {
            return Err(Invalid("Verification challenge has expired").into());
        }
        let payload = verification_mail::encode(delivery.recipient, delivery.code)?;
        transaction.enqueue_mail(&metadata, &payload, now).await
    }
}
