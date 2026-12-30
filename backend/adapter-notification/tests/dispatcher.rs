mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_notification::{DispatchOutcome, DispatchPolicy, DispatchSettings, OutboxDispatcher};
use async_trait::async_trait;
use finds_application::ports::*;
use finds_application::testing::ManualClock;
use finds_application::{Error, Result};
use finds_domain::time::Instant;
use mail::testing::RecordingTransport;
use mail::{
    DeliveryContext, DeliveryResult, ExpiringTransport, MailFailure, MailMessage, MailMessageId, MailProvider,
    MailTransport, Mailbox, PriorityTransport, RetryPolicy, RetryTransport,
};
use support::{FakeOutbox, RecordedMetrics, crypto};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const START: i64 = 1_790_121_600;

fn at(seconds: i64) -> Instant {
    Instant::from_epoch_seconds(START + seconds)
}

fn provider() -> MailProvider {
    MailProvider::unchecked_static("scripted")
}

fn accepted() -> DeliveryResult {
    DeliveryResult::Accepted { provider: provider(), message_id: "receipt".into() }
}

fn rejected(failure: MailFailure, retryable: bool) -> DeliveryResult {
    DeliveryResult::Rejected { provider: provider(), failure, retryable }
}

fn indeterminate(failure: MailFailure) -> DeliveryResult {
    DeliveryResult::Indeterminate { provider: provider(), failure }
}

type Respond = dyn Fn() -> DeliveryResult + Send + Sync;

struct Transport {
    respond: Box<Respond>,
    latency: Duration,
    sent: Arc<Mutex<Vec<(MailMessageId, DeliveryContext)>>>,
}

#[async_trait]
impl MailTransport for Transport {
    fn provider(&self) -> MailProvider {
        provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        self.sent.lock().unwrap().push((message.id, context.clone()));
        tokio::time::sleep(self.latency).await;
        (self.respond)()
    }
}

struct SteeredCrypto {
    clock: Arc<ManualClock>,
    after_decrypt: Option<Instant>,
}

impl MailPayloadCrypto for SteeredCrypto {
    fn encrypt(&self, metadata: &MailPayloadMetadata, plaintext: &[u8]) -> Result<EncryptedMailPayload> {
        crypto().encrypt(metadata, plaintext)
    }

    fn decrypt(&self, metadata: &MailPayloadMetadata, payload: &EncryptedMailPayload) -> Result<Zeroizing<Vec<u8>>> {
        self.clock.set(self.after_decrypt.ok_or(Error::Invariant("Unable to decrypt mail payload"))?);
        crypto().decrypt(metadata, payload)
    }

    fn fingerprint_receipt(&self, provider: &MailProvider, receipt: &str, key_version: i32) -> Result<String> {
        crypto().fingerprint_receipt(provider, receipt, key_version)
    }
}

struct Fixture {
    clock: Arc<ManualClock>,
    outbox: Arc<FakeOutbox>,
    metrics: Arc<RecordedMetrics>,
    sent: Arc<Mutex<Vec<(MailMessageId, DeliveryContext)>>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            clock: Arc::new(ManualClock::new(at(0))),
            outbox: Arc::default(),
            metrics: Arc::default(),
            sent: Arc::default(),
        }
    }

    async fn enqueue(&self) -> MailMessageId {
        let clock: Arc<dyn Clock> = self.clock.clone();
        self.outbox.enqueue_through_notifier(&clock, at(600)).await
    }

    fn transport(&self, respond: impl Fn() -> DeliveryResult + Send + Sync + 'static) -> Transport {
        Transport { respond: Box::new(respond), latency: Duration::ZERO, sent: self.sent.clone() }
    }

    fn dispatcher(&self, transport: impl MailTransport + 'static) -> OutboxDispatcher {
        OutboxDispatcher {
            outbox: self.outbox.clone(),
            crypto: Arc::new(crypto()),
            transport: Arc::new(transport),
            sender: Mailbox::new("verify@finds.team", None).unwrap(),
            clock: self.clock.clone(),
            policy: DispatchPolicy::new(DispatchSettings::default()).unwrap(),
            metrics: self.metrics.clone(),
            shutdown: CancellationToken::new(),
        }
    }

    fn answering(&self, result: DeliveryResult) -> OutboxDispatcher {
        self.dispatcher(self.transport(move || result.clone()))
    }

    fn steered(&self, after_decrypt: Option<Instant>) -> OutboxDispatcher {
        let crypto = Arc::new(SteeredCrypto { clock: self.clock.clone(), after_decrypt });
        OutboxDispatcher { crypto, ..self.answering(accepted()) }
    }

    fn sent(&self) -> Vec<MailMessageId> {
        self.sent.lock().unwrap().iter().map(|(id, _)| *id).collect()
    }

    fn results(&self) -> Vec<DeliveryResult> {
        self.outbox.attempts().into_iter().map(|attempt| attempt.result).collect()
    }
}

fn policy(change: impl FnOnce(&mut DispatchSettings)) -> std::result::Result<DispatchPolicy, finds_domain::Invalid> {
    let mut settings = DispatchSettings::default();
    change(&mut settings);
    DispatchPolicy::new(settings)
}

#[tokio::test(start_paused = true)]
async fn acceptance_is_recorded_once_redacts_and_describes_the_attempt() {
    let fixture = Fixture::new();
    let id = fixture.enqueue().await;
    fixture.clock.set(at(15));
    let dispatcher = fixture.answering(accepted());
    assert_eq!(dispatcher.dispatch().await.unwrap(), 1);
    assert_eq!(dispatcher.dispatch().await.unwrap(), 0);
    assert_eq!(fixture.sent(), [id]);
    assert_eq!(fixture.results(), [accepted()]);
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Accepted]);
    assert_eq!(*fixture.metrics.ages.lock().unwrap(), [Duration::from_secs(15)]);
    assert_eq!(fixture.outbox.held_payloads(), 0);
    let context = fixture.sent.lock().unwrap()[0].1.clone();
    assert_eq!((context.attempt, context.purpose.as_deref()), (1, Some("ENROLLMENT")));
    assert!(context.correlation_id.is_some());
    assert_eq!(context.deadline, Some(tokio::time::Instant::now() + Duration::from_secs(30)));
}

#[tokio::test(start_paused = true)]
async fn temporary_rejections_are_retried_with_the_same_id_until_attempts_run_out() {
    let fixture = Fixture::new();
    let id = fixture.enqueue().await;
    let dispatcher = fixture.answering(rejected(MailFailure::Network, true));
    for (second, dispatched) in [(0, 1), (9, 0), (10, 1), (39, 0), (40, 1), (80, 0)] {
        fixture.clock.set(at(second));
        assert_eq!(dispatcher.dispatch().await.unwrap(), dispatched, "at {second}s");
    }
    assert_eq!(fixture.sent(), [id; 3]);
    assert_eq!(fixture.outbox.attempts().iter().map(|attempt| attempt.number).collect::<Vec<_>>(), [1, 2, 3]);
    use DispatchOutcome::*;
    assert_eq!(fixture.metrics.outcomes(), [RetryScheduled, RetryScheduled, Failed]);
    assert_eq!(fixture.outbox.held_payloads(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_would_start_after_expiry_fails_instead() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.clock.set(at(590));
    fixture.answering(rejected(MailFailure::Network, true)).dispatch().await.unwrap();
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Failed]);
    assert_eq!(fixture.outbox.held_payloads(), 0);
}

#[tokio::test(start_paused = true)]
async fn permanent_failure_redacts_while_indeterminate_holds_the_payload_until_expiry() {
    let fixture = Fixture::new();
    for result in [rejected(MailFailure::InvalidRecipient, false), indeterminate(MailFailure::Timeout)] {
        fixture.enqueue().await;
        let dispatcher = fixture.answering(result);
        assert_eq!(dispatcher.dispatch().await.unwrap(), 1);
        assert_eq!(dispatcher.dispatch().await.unwrap(), 0);
    }
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Failed, DispatchOutcome::Indeterminate]);
    assert_eq!(fixture.outbox.held_payloads(), 1);
    fixture.clock.set(at(600));
    assert_eq!(fixture.answering(accepted()).dispatch().await.unwrap(), 0);
    assert_eq!(fixture.outbox.held_payloads(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_recovered_lease_is_held_without_decrypting_or_sending() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.outbox.lease_next("crashed", at(0), Duration::from_secs(1)).await.unwrap().unwrap();
    fixture.clock.set(at(2));
    assert_eq!(fixture.steered(None).dispatch().await.unwrap(), 1);
    assert!(fixture.sent().is_empty());
    let provider = MailProvider::unchecked_static("outbox-recovery");
    assert_eq!(fixture.results(), [DeliveryResult::Indeterminate { provider, failure: MailFailure::Unknown }]);
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Indeterminate]);
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_payload_fails_permanently_without_sending() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    assert_eq!(fixture.steered(None).dispatch().await.unwrap(), 1);
    assert!(fixture.sent().is_empty());
    let provider = MailProvider::unchecked_static("outbox-payload");
    let expected = DeliveryResult::Rejected { provider, failure: MailFailure::InvalidMessage, retryable: false };
    assert_eq!(fixture.results(), [expected]);
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Failed]);
}

#[tokio::test(start_paused = true)]
async fn expiry_is_checked_again_after_decrypting() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.steered(Some(at(600))).dispatch().await.unwrap();
    assert!(fixture.sent().is_empty() && fixture.results().is_empty());
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Expired]);
    assert_eq!(fixture.outbox.held_payloads(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_expired_lease_never_sends_and_is_recovered_by_the_same_scan() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.steered(Some(at(121))).dispatch().await.unwrap();
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::LeaseLost, DispatchOutcome::Indeterminate]);
    fixture.answering(accepted()).dispatch().await.unwrap();
    assert!(fixture.sent().is_empty());
    assert_eq!(fixture.results().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn batches_are_bounded_and_slow_sends_do_not_age_later_leases() {
    let fixture = Fixture::new();
    for _ in 0..4 {
        fixture.enqueue().await;
    }
    let clock = fixture.clock.clone();
    let slow = fixture.transport(move || {
        clock.set(clock.now().saturating_add(Duration::from_secs(20)));
        accepted()
    });
    let policy = policy(|settings| {
        settings.batch_size = 3;
        settings.lease_duration = Duration::from_secs(35);
    });
    let dispatcher = OutboxDispatcher { policy: policy.unwrap(), ..fixture.dispatcher(slow) };
    assert_eq!(dispatcher.dispatch().await.unwrap(), 3);
    assert_eq!(dispatcher.dispatch().await.unwrap(), 1);
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Accepted; 4]);
}

#[tokio::test(start_paused = true)]
async fn a_send_past_the_deadline_is_indeterminate() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    let slow = Transport { latency: Duration::from_secs(31), ..fixture.transport(accepted) };
    let started = tokio::time::Instant::now();
    fixture.dispatcher(slow).dispatch().await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_secs(30));
    assert_eq!(fixture.results(), [indeterminate(MailFailure::Timeout)]);
}

#[tokio::test(start_paused = true)]
async fn the_deadline_never_outlasts_the_message() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.clock.set(at(595));
    let slow = Transport { latency: Duration::from_secs(6), ..fixture.transport(accepted) };
    let started = tokio::time::Instant::now();
    fixture.dispatcher(slow).dispatch().await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn shutdown_interrupts_a_send_and_leaves_its_lease_for_recovery() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    fixture.enqueue().await;
    let slow = Transport { latency: Duration::from_secs(20), ..fixture.transport(accepted) };
    let dispatcher = fixture.dispatcher(slow);
    let shutdown = dispatcher.shutdown.clone();
    let stop = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        shutdown.cancel();
    };
    let started = tokio::time::Instant::now();
    let (dispatched, ()) = tokio::join!(dispatcher.dispatch(), stop);
    assert_eq!(dispatched.unwrap(), 1);
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert_eq!(fixture.sent().len(), 1);
    assert!(fixture.results().is_empty() && fixture.metrics.outcomes().is_empty());
    assert_eq!(dispatcher.dispatch().await.unwrap(), 0);
    fixture.clock.set(at(121));
    fixture.answering(accepted()).dispatch().await.unwrap();
    assert_eq!(fixture.sent().len(), 2);
    let mut outcomes = fixture.metrics.outcomes();
    outcomes.sort();
    assert_eq!(outcomes, [DispatchOutcome::Accepted, DispatchOutcome::Indeterminate]);
}

#[tokio::test(start_paused = true)]
async fn expiry_during_provider_retries_suppresses_the_fallback() {
    let fixture = Fixture::new();
    fixture.enqueue().await;
    let clock = fixture.clock.clone();
    let first = fixture.transport(move || {
        clock.set(at(600));
        rejected(MailFailure::Network, true)
    });
    let hour = Duration::from_secs(3600);
    let retry = RetryTransport::new(ExpiringTransport(first), RetryPolicy::new(3, hour, hour, 0.0).unwrap());
    let fallback = Arc::new(RecordingTransport::new(MailProvider::unchecked_static("fallback")));
    let second = ExpiringTransport(fallback.clone());
    let pool = PriorityTransport::new(vec![(100, Box::new(retry)), (50, Box::new(second))]).unwrap();
    fixture.dispatcher(pool).dispatch().await.unwrap();
    assert_eq!(fixture.sent().len(), 1);
    assert!(fallback.messages().is_empty() && fixture.results().is_empty());
    assert_eq!(fixture.metrics.outcomes(), [DispatchOutcome::Expired]);
    assert_eq!(fixture.outbox.held_payloads(), 0);
}

#[test]
fn unsafe_policies_are_rejected() {
    let seconds = Duration::from_secs;
    assert!(policy(|_| {}).is_ok());
    for owner in ["", " ", "a\nb", &"a".repeat(129)] {
        assert!(policy(|settings| settings.owner = owner.into()).is_err());
    }
    for size in [0, 1001] {
        assert!(policy(|settings| settings.batch_size = size).is_err());
    }
    for attempts in [0, 21] {
        assert!(policy(|settings| settings.max_attempts = attempts).is_err());
    }
    for (send, lease) in [(0, 120), (301, 3600), (30, 34), (30, 3601)] {
        let changed =
            policy(|settings| (settings.send_timeout, settings.lease_duration) = (seconds(send), seconds(lease)));
        assert!(changed.is_err(), "{send}s {lease}s");
    }
    for delays in [vec![], vec![seconds(0)], vec![seconds(3601)], vec![seconds(30), seconds(10)]] {
        assert!(policy(|settings| settings.retry_delays = delays).is_err());
    }
}
