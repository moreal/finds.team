mod support;

use std::time::Duration;

use finds_application::ports::*;
use mail::{DeliveryResult, MailFailure, MailMessageId, MailProvider};
use sqlx::Row;
use support::*;
use uuid::Uuid;

const MINUTE: Duration = Duration::from_secs(60);
const RECEIPT: &str = "private@example.test receipt";

fn metadata(id: u128) -> MailPayloadMetadata {
    MailPayloadMetadata {
        id: MailMessageId(Uuid::from_u128(id)),
        purpose: VerificationPurpose::Enrollment,
        expires_at: after(600),
        correlation_id: Uuid::from_u128(id + 100),
    }
}

async fn enqueue(database: &Database, id: u128) {
    let mut tx = database.begin().await;
    tx.enqueue_mail(&metadata(id), b"secret", now()).await.unwrap();
    tx.commit().await.unwrap();
}

async fn lease(database: &Database, seconds: u64) -> Option<MailOutboxLease> {
    database.store.lease_next("worker", after(seconds), MINUTE).await.unwrap()
}

fn provider() -> MailProvider {
    MailProvider::unchecked_static("smtp")
}

fn accepted() -> DeliveryResult {
    DeliveryResult::Accepted { provider: provider(), message_id: RECEIPT.into() }
}

fn rejected(retryable: bool) -> DeliveryResult {
    DeliveryResult::Rejected { provider: provider(), failure: MailFailure::Throttled, retryable }
}

fn indeterminate() -> DeliveryResult {
    DeliveryResult::Indeterminate { provider: provider(), failure: MailFailure::Timeout }
}

async fn state(database: &Database) -> (String, bool) {
    let row = database.row("SELECT state, payload_ciphertext IS NOT NULL FROM mail_outbox").await;
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn mail_is_leased_in_order_and_decrypts_with_its_stored_metadata() {
    let database = Database::new().await;
    for id in [2, 1] {
        enqueue(&database, id).await;
    }
    let first = lease(&database, 0).await.unwrap();
    assert_eq!((first.metadata.clone(), first.recovered, first.created_at), (metadata(1), false, now()));
    assert_eq!(first.expires_at, after(60));
    assert_eq!(crypto().decrypt(&first.metadata, &first.payload).unwrap().as_slice(), b"secret");
    assert_eq!(lease(&database, 0).await.unwrap().metadata.id, metadata(2).id);
    assert!(lease(&database, 0).await.is_none());
}

#[tokio::test]
async fn messages_are_unique_and_must_expire_in_the_future() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    let mut tx = database.begin().await;
    assert!(tx.enqueue_mail(&metadata(1), b"secret", now()).await.is_err());
    let mut tx = database.begin().await;
    assert!(tx.enqueue_mail(&metadata(2), b"secret", after(600)).await.is_err());
    drop(tx);
    assert_eq!(database.count("mail_outbox").await, 1);
}

#[tokio::test]
async fn a_worker_skips_rows_locked_by_another() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    enqueue(&database, 2).await;
    let mut other = database.owner.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM mail_outbox ORDER BY message_id LIMIT 1 FOR UPDATE").execute(&mut *other).await.unwrap();
    assert_eq!(lease(&database, 0).await.unwrap().metadata.id, metadata(2).id);
}

#[tokio::test]
async fn an_expired_lease_is_recovered_and_fences_its_former_owner() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    let stale = lease(&database, 0).await.unwrap();
    assert!(lease(&database, 59).await.is_none());
    let recovered = lease(&database, 60).await.unwrap();
    assert!(recovered.recovered && recovered.token != stale.token);
    let store = &database.store;
    assert_eq!(store.record_attempt(&stale, &accepted(), after(60)).await.unwrap(), None);
    assert!(!store.complete(&stale, &accepted(), after(60)).await.unwrap());
    assert!(!store.reschedule(&stale, after(90), after(60)).await.unwrap());
    assert!(!store.complete(&recovered, &accepted(), after(120)).await.unwrap(), "its own lease expired");
    assert!(store.complete(&recovered, &indeterminate(), after(61)).await.unwrap());
    assert_eq!(state(&database).await, ("INDETERMINATE".into(), true));
    assert!(lease(&database, 300).await.is_none(), "an unknown outcome is never sent again");
    assert_eq!(store.redact_expired(after(599)).await.unwrap(), 0);
    assert_eq!(store.redact_expired(after(600)).await.unwrap(), 1);
    assert_eq!(state(&database).await, ("EXPIRED".into(), false));
}

#[tokio::test]
async fn attempts_are_numbered_and_rescheduled() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    let store = &database.store;
    let first = lease(&database, 0).await.unwrap();
    assert_eq!(store.record_attempt(&first, &rejected(true), after(1)).await.unwrap(), Some(1));
    assert!(store.complete(&first, &rejected(true), after(1)).await.is_err());
    assert!(store.reschedule(&first, now(), after(1)).await.is_err());
    assert!(store.reschedule(&first, after(11), after(1)).await.unwrap());
    assert!(lease(&database, 10).await.is_none());
    let second = lease(&database, 11).await.unwrap();
    assert!(!second.recovered);
    assert_eq!(store.record_attempt(&second, &accepted(), after(12)).await.unwrap(), Some(2));
    assert!(store.complete(&second, &accepted(), after(12)).await.unwrap());
    assert_eq!(state(&database).await, ("ACCEPTED".into(), false));
    let fingerprint = crypto().fingerprint_receipt(&provider(), RECEIPT, 1).unwrap();
    for table in ["mail_outbox", "mail_delivery_attempts"] {
        let rows = database.text(format!("SELECT string_agg(row_to_json(t)::text, ' ') FROM {table} t")).await.unwrap();
        assert!(rows.contains(&fingerprint) && !rows.contains("private@"));
    }
    assert_eq!(store.redact_expired(after(600)).await.unwrap(), 0);
    assert_eq!(database.count("mail_delivery_attempts").await, 2);
}

#[tokio::test]
async fn a_final_rejection_redacts_the_payload() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    let leased = lease(&database, 0).await.unwrap();
    assert!(database.store.complete(&leased, &rejected(false), after(1)).await.unwrap());
    assert_eq!(state(&database).await, ("FAILED".into(), false));
}

#[tokio::test]
async fn expired_mail_is_never_leased_and_leases_end_with_the_payload() {
    let database = Database::new().await;
    enqueue(&database, 1).await;
    assert_eq!(lease(&database, 590).await.unwrap().expires_at, after(600));
    assert!(lease(&database, 600).await.is_none());
    assert_eq!(database.store.redact_expired(after(600)).await.unwrap(), 1);
    for owner in ["", " ", "line\nbreak"] {
        assert!(database.store.lease_next(owner, now(), MINUTE).await.is_err());
    }
}
