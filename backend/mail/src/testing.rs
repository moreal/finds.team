//! In-memory transports for tests and explicitly local deployments.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;

use crate::{DeliveryContext, DeliveryResult, MailMessage, MailProvider, MailTransport};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Accepts and remembers every message.
pub struct RecordingTransport {
    provider: MailProvider,
    messages: Mutex<Vec<MailMessage>>,
}

impl RecordingTransport {
    pub fn new(provider: MailProvider) -> Self {
        Self { provider, messages: Mutex::default() }
    }

    pub fn messages(&self) -> Vec<MailMessage> {
        lock(&self.messages).clone()
    }
}

#[async_trait]
impl MailTransport for RecordingTransport {
    fn provider(&self) -> MailProvider {
        self.provider.clone()
    }

    async fn send(&self, message: &MailMessage, _: &DeliveryContext) -> DeliveryResult {
        lock(&self.messages).push(message.clone());
        DeliveryResult::Accepted { provider: self.provider.clone(), message_id: message.id.to_string() }
    }
}

/// Returns queued results in order and records the context of each attempt.
pub struct ScriptedTransport {
    provider: MailProvider,
    results: Mutex<VecDeque<DeliveryResult>>,
    attempts: Mutex<Vec<DeliveryContext>>,
}

impl ScriptedTransport {
    pub fn new(provider: MailProvider, results: impl IntoIterator<Item = DeliveryResult>) -> Self {
        Self { provider, results: Mutex::new(results.into_iter().collect()), attempts: Mutex::default() }
    }

    pub fn attempts(&self) -> Vec<DeliveryContext> {
        lock(&self.attempts).clone()
    }
}

#[async_trait]
impl MailTransport for ScriptedTransport {
    fn provider(&self) -> MailProvider {
        self.provider.clone()
    }

    /// # Panics
    /// Panics when the script is exhausted.
    async fn send(&self, _: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        lock(&self.attempts).push(context.clone());
        lock(&self.results).pop_front().expect("scripted mail transport result queue exhausted")
    }
}
