use std::sync::Arc;

use adapter_notification::VerificationNotifier;
use finds_application::Result;
use finds_application::ports::*;
use finds_application::testing::{InMemoryStore, ManualClock};
use finds_domain::identity::EmailAddress;
use finds_domain::time::Instant;
use mail::MailMessageId;
use uuid::Uuid;

const NOW: &str = "2026-09-23T01:02:03Z";

async fn deliver(transaction: &mut dyn Transaction, recipient: &str, expires_at: &str) -> Result<()> {
    let notifier = VerificationNotifier { clock: Arc::new(ManualClock::new(NOW.parse().unwrap())) };
    let delivery = VerificationDelivery {
        id: Uuid::from_u128(1),
        recipient: &EmailAddress::new(recipient).unwrap(),
        purpose: VerificationPurpose::Recovery,
        code: &VerificationCode::new("01234567").unwrap(),
        expires_at: expires_at.parse::<Instant>().unwrap(),
        correlation_id: Uuid::from_u128(2),
    };
    notifier.deliver(transaction, delivery).await
}

#[tokio::test]
async fn a_code_is_queued_only_when_the_callers_transaction_commits() {
    let store = InMemoryStore::default();
    for commit in [false, true] {
        let mut transaction = store.begin().await.unwrap();
        deliver(&mut *transaction, "private@example.test", "2026-09-23T01:12:03.123456789Z").await.unwrap();
        if commit {
            transaction.commit().await.unwrap();
        } else {
            drop(transaction);
            assert!(store.state().await.mail.is_empty());
        }
    }
    let mail = store.state().await.mail;
    assert_eq!(mail.len(), 1);
    let expected = MailPayloadMetadata {
        id: MailMessageId(Uuid::from_u128(1)),
        purpose: VerificationPurpose::Recovery,
        expires_at: "2026-09-23T01:12:03.123456Z".parse().unwrap(),
        correlation_id: Uuid::from_u128(2),
    };
    assert_eq!(mail[0].metadata, expected);
    assert_eq!(mail[0].plaintext, b"\0\0\0\x01\0\x14private@example.test\0\x0801234567");
}

#[tokio::test]
async fn expired_codes_are_never_queued() {
    let store = InMemoryStore::default();
    for expires_at in [NOW, "2026-09-23T01:02:03.000000999Z"] {
        let mut transaction = store.begin().await.unwrap();
        let error = deliver(&mut *transaction, "private@example.test", expires_at).await.unwrap_err();
        assert!(!error.to_string().contains("private"));
        transaction.commit().await.unwrap();
    }
    assert!(store.state().await.mail.is_empty());
}
