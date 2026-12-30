use std::sync::{Arc, Mutex};
use std::time::Duration;

use mail::testing::{RecordingTransport, ScriptedTransport};
use mail::*;
use tokio::time::Instant;
use uuid::Uuid;

fn message() -> MailMessage {
    let mailbox = |address| Mailbox::new(address, None).unwrap();
    MailMessage::new(
        MailMessageId(Uuid::from_u128(7)),
        mailbox("sender@example.test"),
        Recipients::new(vec![mailbox("to@example.test")], vec![], vec![]).unwrap(),
        "Subject".into(),
        MailContent::new(Some("text".into()), None).unwrap(),
        [],
        None,
    )
    .unwrap()
}

fn provider(name: &'static str) -> MailProvider {
    MailProvider::unchecked_static(name)
}

fn accepted(name: &'static str) -> DeliveryResult {
    DeliveryResult::Accepted { provider: provider(name), message_id: "receipt".into() }
}

fn rejected(name: &'static str, retryable: bool) -> DeliveryResult {
    DeliveryResult::Rejected { provider: provider(name), failure: MailFailure::Throttled, retryable }
}

fn indeterminate(name: &'static str) -> DeliveryResult {
    DeliveryResult::Indeterminate { provider: provider(name), failure: MailFailure::Timeout }
}

fn scripted(name: &'static str, results: Vec<DeliveryResult>) -> Arc<ScriptedTransport> {
    Arc::new(ScriptedTransport::new(provider(name), results))
}

fn policy(attempts: u32) -> RetryPolicy {
    RetryPolicy::new(attempts, Duration::from_secs(1), Duration::from_secs(10), 0.0).unwrap()
}

#[tokio::test(start_paused = true)]
async fn retry_stops_at_the_first_definite_outcome() {
    for (results, attempts) in [
        (vec![accepted("one")], 1),
        (vec![rejected("one", false)], 1),
        (vec![indeterminate("one")], 1),
        (vec![rejected("one", true), accepted("one")], 2),
        (vec![rejected("one", true), rejected("one", true), rejected("one", true)], 3),
    ] {
        let expected = results.last().cloned().unwrap();
        let child = scripted("one", results);
        let transport = RetryTransport::new(child.clone(), policy(3));
        assert_eq!(transport.send(&message(), &DeliveryContext::default()).await, expected);
        let numbers: Vec<_> = child.attempts().iter().map(|context| context.attempt).collect();
        assert_eq!(numbers, (1..=attempts).collect::<Vec<_>>());
    }
}

#[tokio::test(start_paused = true)]
async fn expiry_is_checked_before_every_retry() {
    let child = scripted("one", vec![rejected("one", true)]);
    let transport = RetryTransport::new(ExpiringTransport(child.clone()), policy(3));
    let context =
        DeliveryContext { deadline: Some(Instant::now() + Duration::from_millis(500)), ..DeliveryContext::default() };
    let expired =
        DeliveryResult::Rejected { provider: provider("one"), failure: MailFailure::Timeout, retryable: false };
    assert_eq!(transport.send(&message(), &context).await, expired);
    assert_eq!(child.attempts().len(), 1);
}

#[tokio::test]
async fn priority_falls_back_only_after_temporary_rejection() {
    for (first, second, expected) in [
        (accepted("high"), vec![], accepted("high")),
        (rejected("high", false), vec![], rejected("high", false)),
        (indeterminate("high"), vec![], indeterminate("high")),
        (rejected("high", true), vec![accepted("low")], accepted("low")),
        (rejected("high", true), vec![rejected("low", true)], rejected("low", true)),
    ] {
        let low = scripted("low", second);
        let high = scripted("high", vec![first]);
        let pool = PriorityTransport::new(vec![(50, Box::new(low)), (100, Box::new(high))]).unwrap();
        assert_eq!(pool.send(&message(), &DeliveryContext::default()).await, expected);
    }
    assert!(PriorityTransport::new(vec![]).is_err());
}

#[derive(Clone, Default)]
struct Observations(Arc<Mutex<Vec<MailAttempt>>>);

impl MailObserver for Observations {
    fn observe(&self, attempt: &MailAttempt) {
        self.0.lock().unwrap().push(attempt.clone());
    }
}

#[tokio::test(start_paused = true)]
async fn each_attempt_is_observed_without_mail_content() {
    let observations = Observations::default();
    let child = scripted("one", vec![rejected("one", true), indeterminate("one")]);
    let transport = RetryTransport::new(ObservedTransport::new(child, observations.clone()), policy(3));
    let context = DeliveryContext {
        purpose: Some("ENROLLMENT".into()),
        correlation_id: Some(Uuid::from_u128(9)),
        ..DeliveryContext::default()
    };
    transport.send(&message(), &context).await;
    let attempts = observations.0.lock().unwrap();
    let classes: Vec<_> = attempts.iter().map(|attempt| (attempt.context.attempt, attempt.result)).collect();
    assert_eq!(classes, [(1, MailResultClass::RetryableRejected), (2, MailResultClass::Indeterminate)]);
    assert_eq!(attempts[1].context.correlation_id, Some(Uuid::from_u128(9)));
    assert!(!format!("{attempts:?}").contains("example.test"));
}

#[tokio::test]
async fn recording_transport_remembers_messages_and_receipts_are_validated() {
    let transport = RecordingTransport::new(provider("recording"));
    let result = transport.send(&message(), &DeliveryContext::default()).await;
    assert!(
        matches!(result, DeliveryResult::Accepted { ref message_id, .. } if *message_id == message().id.to_string())
    );
    assert_eq!(transport.messages(), [message()]);
    for receipt in [None, Some(""), Some("a\r\nb")] {
        let result = DeliveryResult::from_receipt(provider("one"), receipt);
        assert!(matches!(result, DeliveryResult::Indeterminate { .. }));
    }
}
