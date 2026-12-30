use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use adapter_notification::{DispatchMetrics, DispatchOutcome, VerificationNotifier};
use adapter_persistence::AesGcmMailPayloadCrypto;
use async_trait::async_trait;
use finds_application::Result;
use finds_application::ports::*;
use finds_application::testing::InMemoryStore;
use finds_domain::identity::EmailAddress;
use finds_domain::time::Instant;
use mail::{DeliveryResult, MailMessageId};
use uuid::Uuid;
use zeroize::Zeroizing;

pub fn crypto() -> AesGcmMailPayloadCrypto {
    AesGcmMailPayloadCrypto::new(1, BTreeMap::from([(1, Zeroizing::new([7; 32]))])).unwrap()
}

struct Row {
    metadata: MailPayloadMetadata,
    payload: Option<EncryptedMailPayload>,
    created_at: Instant,
    due_at: Instant,
    attempts: u32,
    lease: Option<(Uuid, Instant)>,
    completed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub id: MailMessageId,
    pub number: u32,
    pub result: DeliveryResult,
}

#[derive(Default)]
pub struct FakeOutbox {
    rows: Mutex<Vec<Row>>,
    attempts: Mutex<Vec<Attempt>>,
}

impl FakeOutbox {
    pub async fn enqueue_through_notifier(&self, clock: &Arc<dyn Clock>, expires_at: Instant) -> MailMessageId {
        let store = InMemoryStore::default();
        let id = Uuid::new_v4();
        let mut transaction = store.begin().await.unwrap();
        let delivery = VerificationDelivery {
            id,
            recipient: &EmailAddress::new("private@example.test").unwrap(),
            purpose: VerificationPurpose::Enrollment,
            code: &VerificationCode::new("01234567").unwrap(),
            expires_at,
            correlation_id: Uuid::new_v4(),
        };
        VerificationNotifier { clock: clock.clone() }.deliver(&mut *transaction, delivery).await.unwrap();
        transaction.commit().await.unwrap();
        let queued = store.state().await.mail.pop().unwrap();
        self.rows().push(Row {
            payload: Some(crypto().encrypt(&queued.metadata, &queued.plaintext).unwrap()),
            metadata: queued.metadata,
            created_at: clock.now(),
            due_at: clock.now(),
            attempts: 0,
            lease: None,
            completed: false,
        });
        MailMessageId(id)
    }

    pub fn attempts(&self) -> Vec<Attempt> {
        self.attempts.lock().unwrap().clone()
    }

    pub fn held_payloads(&self) -> usize {
        self.rows().iter().filter(|row| row.payload.is_some()).count()
    }

    fn rows(&self) -> MutexGuard<'_, Vec<Row>> {
        self.rows.lock().unwrap()
    }

    fn owned<T>(&self, lease: &MailOutboxLease, now: Instant, change: impl FnOnce(&mut Row) -> T) -> Option<T> {
        let mut rows = self.rows();
        let row = rows.iter_mut().find(|row| row.metadata.id == lease.metadata.id)?;
        let current = row.lease.is_some_and(|(token, until)| token == lease.token && until > now);
        (current && row.metadata.expires_at > now).then(|| change(row))
    }
}

#[async_trait]
impl MailOutbox for FakeOutbox {
    async fn lease_next(&self, _: &str, now: Instant, ttl: Duration) -> Result<Option<MailOutboxLease>> {
        let mut rows = self.rows();
        let due = rows.iter_mut().find(|row| {
            let free = row.lease.is_none_or(|(_, until)| until <= now);
            !row.completed && free && row.due_at <= now && row.metadata.expires_at > now
        });
        Ok(due.map(|row| {
            let token = Uuid::new_v4();
            let expires_at = now.saturating_add(ttl).min(row.metadata.expires_at);
            let recovered = row.lease.replace((token, expires_at)).is_some();
            MailOutboxLease {
                metadata: row.metadata.clone(),
                payload: row.payload.clone().unwrap(),
                token,
                expires_at,
                recovered,
                created_at: row.created_at,
            }
        }))
    }

    async fn record_attempt(
        &self,
        lease: &MailOutboxLease,
        result: &DeliveryResult,
        now: Instant,
    ) -> Result<Option<u32>> {
        let number = self.owned(lease, now, |row| {
            row.attempts += 1;
            row.attempts
        });
        if let Some(number) = number {
            let attempt = Attempt { id: lease.metadata.id, number, result: result.clone() };
            self.attempts.lock().unwrap().push(attempt);
        }
        Ok(number)
    }

    async fn complete(&self, lease: &MailOutboxLease, result: &DeliveryResult, now: Instant) -> Result<bool> {
        assert!(!result.is_retryable(), "retryable mail must be rescheduled");
        let completed = self.owned(lease, now, |row| {
            row.completed = true;
            row.lease = None;
            if !matches!(result, DeliveryResult::Indeterminate { .. }) {
                row.payload = None;
            }
        });
        Ok(completed.is_some())
    }

    async fn reschedule(&self, lease: &MailOutboxLease, next_attempt_at: Instant, now: Instant) -> Result<bool> {
        let rescheduled = self.owned(lease, now, |row| {
            row.due_at = next_attempt_at;
            row.lease = None;
        });
        Ok(rescheduled.is_some())
    }

    async fn redact_expired(&self, now: Instant) -> Result<u64> {
        let mut redacted = 0;
        for row in self.rows().iter_mut().filter(|row| row.metadata.expires_at <= now) {
            redacted += u64::from(row.payload.take().is_some());
        }
        Ok(redacted)
    }
}

#[derive(Default)]
pub struct RecordedMetrics {
    pub outcomes: Mutex<Vec<DispatchOutcome>>,
    pub ages: Mutex<Vec<Duration>>,
}

impl RecordedMetrics {
    pub fn outcomes(&self) -> Vec<DispatchOutcome> {
        self.outcomes.lock().unwrap().clone()
    }
}

impl DispatchMetrics for RecordedMetrics {
    fn record(&self, outcome: DispatchOutcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }

    fn queue_age(&self, age: Duration) {
        self.ages.lock().unwrap().push(age);
    }
}
