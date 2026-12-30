use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use finds_domain::Invalid;
use finds_domain::identity::EmailAddress;
use finds_domain::time::Instant;
use mail::{DeliveryResult, MailMessageId, MailProvider};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Transaction, VerificationCode, VerificationPurpose};
use crate::{Result, require};

/// Non-sensitive routing metadata. The recipient, code and template data belong in the payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailPayloadMetadata {
    pub id: MailMessageId,
    pub purpose: VerificationPurpose,
    pub expires_at: Instant,
    pub correlation_id: Uuid,
}

#[derive(Clone, PartialEq, Eq)]
pub struct EncryptedMailPayload {
    pub ciphertext: Vec<u8>,
    pub nonce: [u8; 12],
    pub key_version: i32,
}

impl EncryptedMailPayload {
    pub fn new(ciphertext: Vec<u8>, nonce: [u8; 12], key_version: i32) -> std::result::Result<Self, Invalid> {
        require(ciphertext.len() >= 16 && key_version > 0, "Invalid encrypted mail payload")?;
        Ok(Self { ciphertext, nonce, key_version })
    }
}

impl fmt::Debug for EncryptedMailPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EncryptedMailPayload(v{}, <redacted>)", self.key_version)
    }
}

/// Implementations use an already loaded external key and perform no network I/O.
pub trait MailPayloadCrypto: Send + Sync {
    fn encrypt(&self, metadata: &MailPayloadMetadata, plaintext: &[u8]) -> Result<EncryptedMailPayload>;

    fn decrypt(&self, metadata: &MailPayloadMetadata, payload: &EncryptedMailPayload) -> Result<Zeroizing<Vec<u8>>>;

    /// An irreversible correlation token. Use the payload's key version for every attempt.
    fn fingerprint_receipt(&self, provider: &MailProvider, receipt: &str, key_version: i32) -> Result<String>;
}

#[derive(Clone, Debug)]
pub struct MailOutboxLease {
    pub metadata: MailPayloadMetadata,
    pub payload: EncryptedMailPayload,
    pub token: Uuid,
    pub expires_at: Instant,
    /// A prior worker may already have sent this message.
    pub recovered: bool,
    pub created_at: Instant,
}

/// Every mutation is fenced by the lease token and a still valid lease; `None` or `false` means
/// ownership was lost.
#[async_trait]
pub trait MailOutbox: Send + Sync {
    /// Leases the next due message. Decrypt and send it only after this returns.
    async fn lease_next(&self, owner: &str, now: Instant, ttl: Duration) -> Result<Option<MailOutboxLease>>;

    /// Records an attempt and returns its number.
    async fn record_attempt(
        &self,
        lease: &MailOutboxLease,
        result: &DeliveryResult,
        now: Instant,
    ) -> Result<Option<u32>>;

    /// Acceptance and permanent rejection redact immediately; an indeterminate result holds the
    /// payload until expiry.
    async fn complete(&self, lease: &MailOutboxLease, result: &DeliveryResult, now: Instant) -> Result<bool>;

    /// The caller must have established that the provider did not accept the message.
    async fn reschedule(&self, lease: &MailOutboxLease, next_attempt_at: Instant, now: Instant) -> Result<bool>;

    async fn redact_expired(&self, now: Instant) -> Result<u64>;
}

pub struct VerificationDelivery<'a> {
    pub id: Uuid,
    pub recipient: &'a EmailAddress,
    pub purpose: VerificationPurpose,
    pub code: &'a VerificationCode,
    pub expires_at: Instant,
    pub correlation_id: Uuid,
}

/// Enqueues within the caller's transaction; provider I/O is not allowed here.
#[async_trait]
pub trait VerificationCodeNotifier: Send + Sync {
    async fn deliver(&self, transaction: &mut dyn Transaction, delivery: VerificationDelivery<'_>) -> Result<()>;
}
