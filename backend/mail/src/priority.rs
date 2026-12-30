use async_trait::async_trait;

use crate::{DeliveryContext, DeliveryResult, InvalidMail, MailMessage, MailProvider, MailTransport, require};

/// Falls back to the next provider only after a definite, temporary rejection. Wrap each entry in
/// its provider-local retry decorator first.
pub struct PriorityTransport {
    transports: Vec<Box<dyn MailTransport>>,
}

impl PriorityTransport {
    /// Higher priorities are tried first; equal priorities keep their given order.
    pub fn new(mut entries: Vec<(i32, Box<dyn MailTransport>)>) -> Result<Self, InvalidMail> {
        require(!entries.is_empty(), "At least one mail provider is required")?;
        entries.sort_by_key(|(priority, _)| std::cmp::Reverse(*priority));
        Ok(Self { transports: entries.into_iter().map(|(_, transport)| transport).collect() })
    }
}

#[async_trait]
impl MailTransport for PriorityTransport {
    fn provider(&self) -> MailProvider {
        MailProvider::unchecked_static("priority-pool")
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        let (last, preferred) = self.transports.split_last().expect("construction requires a provider");
        for transport in preferred {
            let result = transport.send(message, context).await;
            if !result.is_retryable() {
                return result;
            }
        }
        last.send(message, context).await
    }
}
