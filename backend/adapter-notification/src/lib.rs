//! Queues verification codes as encrypted mail and delivers the queue.

mod dispatcher;
mod notifier;
mod verification_mail;

pub use dispatcher::{DispatchMetrics, DispatchOutcome, DispatchPolicy, DispatchSettings, OutboxDispatcher};
pub use notifier::VerificationNotifier;
