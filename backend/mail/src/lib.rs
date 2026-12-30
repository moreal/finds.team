//! Provider-neutral mail types, the transport contract, and composable transport decorators.

mod observed;
mod priority;
mod retry;
pub mod testing;
mod transport;
mod types;

pub use observed::{MailAttempt, MailObserver, MailResultClass, ObservedTransport};
pub use priority::PriorityTransport;
pub use retry::{RetryPolicy, RetryTransport};
pub use transport::{DeliveryContext, DeliveryResult, ExpiringTransport, MailFailure, MailTransport};
pub use types::{MailContent, MailMessage, MailMessageId, MailProvider, Mailbox, Recipients};

/// A value rejected at construction. The message is static so it can never echo mail content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidMail(pub &'static str);

fn require(condition: bool, message: &'static str) -> Result<(), InvalidMail> {
    if condition { Ok(()) } else { Err(InvalidMail(message)) }
}
