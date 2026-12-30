use std::sync::Arc;
use std::time::Duration;

use finds_application::Result;
use finds_application::ports::{Clock, MailOutbox, MailOutboxLease, MailPayloadCrypto};
use finds_domain::Invalid;
use finds_domain::text::is_blank;
use mail::{DeliveryContext, DeliveryResult, MailFailure, MailMessage, MailProvider, MailTransport, Mailbox};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use crate::verification_mail;

#[derive(Clone, Debug)]
pub struct DispatchSettings {
    pub owner: String,
    pub batch_size: usize,
    pub lease_duration: Duration,
    pub send_timeout: Duration,
    pub max_attempts: u32,
    /// The delay after each attempt; the last one repeats.
    pub retry_delays: Vec<Duration>,
}

impl Default for DispatchSettings {
    fn default() -> Self {
        Self {
            owner: "mail-worker".into(),
            batch_size: 20,
            lease_duration: Duration::from_secs(120),
            send_timeout: Duration::from_secs(30),
            max_attempts: 3,
            retry_delays: vec![Duration::from_secs(10), Duration::from_secs(30)],
        }
    }
}

/// Validated [`DispatchSettings`].
#[derive(Clone, Debug)]
pub struct DispatchPolicy(DispatchSettings);

impl DispatchPolicy {
    pub fn new(settings: DispatchSettings) -> std::result::Result<Self, Invalid> {
        const SHORTEST: Duration = Duration::from_millis(1);
        const HOUR: Duration = Duration::from_secs(3600);
        const LEASE_MARGIN: Duration = Duration::from_secs(5);
        let DispatchSettings { owner, batch_size, lease_duration, send_timeout, max_attempts, retry_delays } =
            &settings;
        if is_blank(owner) || owner.len() > 128 || owner.contains(char::is_control) {
            return Err(Invalid("Invalid mail lease owner"));
        }
        if !(1..=1000).contains(batch_size) || !(1..=20).contains(max_attempts) {
            return Err(Invalid("Invalid mail dispatch bounds"));
        }
        if !(SHORTEST..=Duration::from_secs(300)).contains(send_timeout)
            || !(*send_timeout + LEASE_MARGIN..=HOUR).contains(lease_duration)
        {
            return Err(Invalid("Invalid mail time bounds"));
        }
        if retry_delays.is_empty()
            || !retry_delays.iter().all(|delay| (SHORTEST..=HOUR).contains(delay))
            || !retry_delays.is_sorted()
        {
            return Err(Invalid("Invalid outbox retry delays"));
        }
        Ok(Self(settings))
    }
}

finds_domain::named_enum! {
    pub enum DispatchOutcome {
        Accepted => "ACCEPTED",
        RetryScheduled => "RETRY_SCHEDULED",
        Failed => "FAILED",
        Indeterminate => "INDETERMINATE",
        Expired => "EXPIRED",
        LeaseLost => "LEASE_LOST",
    }
}

pub trait DispatchMetrics: Send + Sync {
    fn record(&self, outcome: DispatchOutcome);

    /// How long a leased message has existed.
    fn queue_age(&self, _age: Duration) {}
}

pub struct OutboxDispatcher {
    pub outbox: Arc<dyn MailOutbox>,
    pub crypto: Arc<dyn MailPayloadCrypto>,
    pub transport: Arc<dyn MailTransport>,
    pub sender: Mailbox,
    pub clock: Arc<dyn Clock>,
    pub policy: DispatchPolicy,
    pub metrics: Arc<dyn DispatchMetrics>,
    /// Interrupts a send. Its lease then expires and is recovered as indeterminate.
    pub shutdown: CancellationToken,
}

impl OutboxDispatcher {
    /// Handles due messages one at a time, up to the batch size, and returns how many it leased.
    pub async fn dispatch(&self) -> Result<usize> {
        let DispatchSettings { owner, batch_size, lease_duration, .. } = &self.policy.0;
        self.outbox.redact_expired(self.clock.now()).await?;
        for dispatched in 0..*batch_size {
            if self.shutdown.is_cancelled() {
                return Ok(dispatched);
            }
            let Some(lease) = self.outbox.lease_next(owner, self.clock.now(), *lease_duration).await? else {
                return Ok(dispatched);
            };
            self.handle(&lease).await?;
        }
        Ok(*batch_size)
    }

    async fn handle(&self, lease: &MailOutboxLease) -> Result<()> {
        self.metrics.queue_age(self.clock.now().since(lease.created_at));
        if !self.is_current(lease).await? {
            return Ok(());
        }
        if lease.recovered {
            let provider = MailProvider::from_static("outbox-recovery");
            let result = DeliveryResult::Indeterminate { provider, failure: MailFailure::Unknown };
            return self.finish(lease, result).await;
        }
        let Some(message) = self.open(lease) else {
            let provider = MailProvider::from_static("outbox-payload");
            let result = DeliveryResult::Rejected { provider, failure: MailFailure::InvalidMessage, retryable: false };
            return self.finish(lease, result).await;
        };
        if !self.is_current(lease).await? {
            return Ok(());
        }
        match self.send(lease, &message).await {
            Some(result) => self.finish(lease, result).await,
            None => Ok(()),
        }
    }

    fn open(&self, lease: &MailOutboxLease) -> Option<MailMessage> {
        let plaintext = self.crypto.decrypt(&lease.metadata, &lease.payload).ok()?;
        verification_mail::render(&lease.metadata, &plaintext, &self.sender).ok()
    }

    async fn send(&self, lease: &MailOutboxLease, message: &MailMessage) -> Option<DeliveryResult> {
        let now = self.clock.now();
        let expiry = lease.expires_at.min(lease.metadata.expires_at);
        let deadline = Instant::now() + self.policy.0.send_timeout.min(expiry.since(now));
        let context = DeliveryContext {
            purpose: Some(lease.metadata.purpose.name().to_owned()),
            correlation_id: Some(lease.metadata.correlation_id),
            deadline: Some(deadline),
            ..DeliveryContext::default()
        };
        let sending = timeout_at(deadline, self.transport.send(message, &context));
        let result = self.shutdown.run_until_cancelled(sending).await?;
        Some(result.unwrap_or_else(|_| DeliveryResult::Indeterminate {
            provider: self.transport.provider(),
            failure: MailFailure::Timeout,
        }))
    }

    async fn is_current(&self, lease: &MailOutboxLease) -> Result<bool> {
        let now = self.clock.now();
        if now >= lease.metadata.expires_at {
            self.outbox.redact_expired(now).await?;
            self.metrics.record(DispatchOutcome::Expired);
            return Ok(false);
        }
        if now >= lease.expires_at {
            self.metrics.record(DispatchOutcome::LeaseLost);
            return Ok(false);
        }
        Ok(true)
    }

    async fn finish(&self, lease: &MailOutboxLease, result: DeliveryResult) -> Result<()> {
        if !self.is_current(lease).await? {
            return Ok(());
        }
        let now = self.clock.now();
        let outcome = match self.outbox.record_attempt(lease, &result, now).await? {
            Some(attempt) => self.settle(lease, result, attempt, now).await?,
            None => DispatchOutcome::LeaseLost,
        };
        self.metrics.record(outcome);
        Ok(())
    }

    async fn settle(
        &self,
        lease: &MailOutboxLease,
        mut result: DeliveryResult,
        attempt: u32,
        now: finds_domain::time::Instant,
    ) -> Result<DispatchOutcome> {
        let DispatchSettings { max_attempts, retry_delays, .. } = &self.policy.0;
        let outcome = match &mut result {
            DeliveryResult::Accepted { .. } => DispatchOutcome::Accepted,
            DeliveryResult::Indeterminate { .. } => DispatchOutcome::Indeterminate,
            DeliveryResult::Rejected { retryable, .. } => {
                let delay = retry_delays[(attempt.saturating_sub(1) as usize).min(retry_delays.len() - 1)];
                let next = now.saturating_add(delay);
                if *retryable && attempt < *max_attempts && next < lease.metadata.expires_at {
                    let rescheduled = self.outbox.reschedule(lease, next, self.clock.now()).await?;
                    return Ok(if rescheduled { DispatchOutcome::RetryScheduled } else { DispatchOutcome::LeaseLost });
                }
                *retryable = false;
                DispatchOutcome::Failed
            }
        };
        let completed = self.outbox.complete(lease, &result, self.clock.now()).await?;
        Ok(if completed { outcome } else { DispatchOutcome::LeaseLost })
    }
}
