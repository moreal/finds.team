mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use adapter_notification::{DispatchOutcome, DispatchPolicy, DispatchSettings, OutboxDispatcher};
use finds_application::ports::Clock;
use mail::testing::RecordingTransport;
use mail::{
    DeliveryResult, ExpiringTransport, MailFailure, MailProvider, Mailbox, PriorityTransport, RetryPolicy,
    RetryTransport,
};
use mail_transports::{SmtpConfig, SmtpTls, SmtpTransport};
use support::{FakeOutbox, RecordedMetrics, crypto};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> finds_domain::time::Instant {
        finds_domain::time::Instant::now().truncated_to_micros()
    }
}

async fn relay_stalling_first_receipt(listener: TcpListener) -> std::io::Result<Vec<String>> {
    let mut messages = Vec::new();
    for stalls in [true, false] {
        let mut stream = BufReader::new(listener.accept().await?.0);
        stream.write_all(b"220 ready\r\n").await?;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 || line == "QUIT\r\n" {
                break;
            }
            if line != "DATA\r\n" {
                stream.write_all(b"250 ok\r\n").await?;
                continue;
            }
            stream.write_all(b"354 send\r\n").await?;
            let mut message = String::new();
            while !message.ends_with("\r\n.\r\n") {
                stream.read_line(&mut message).await?;
            }
            messages.push(message);
            if stalls {
                stream.read_to_end(&mut Vec::new()).await?;
                break;
            }
            stream.write_all(b"250 accepted\r\n").await?;
        }
    }
    Ok(messages)
}

#[tokio::test]
async fn a_stalled_submission_ends_at_the_deadline_without_fallback_and_the_next_mail_proceeds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp = SmtpTransport::new(SmtpConfig {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        tls: SmtpTls::None,
        credentials: None,
        connect_timeout: Duration::from_secs(10),
        read_timeout: Duration::from_secs(10),
    })
    .unwrap();
    let relay = tokio::spawn(relay_stalling_first_receipt(listener));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let expires_at = clock.now().saturating_add(Duration::from_secs(60));
    let outbox = Arc::new(FakeOutbox::default());
    let ids = [
        outbox.enqueue_through_notifier(&clock, expires_at).await,
        outbox.enqueue_through_notifier(&clock, expires_at).await,
    ];
    let delay = Duration::from_millis(10);
    let retry = RetryTransport::new(ExpiringTransport(smtp), RetryPolicy::new(3, delay, delay, 0.0).unwrap());
    let fallback = Arc::new(RecordingTransport::new(MailProvider::unchecked_static("fallback")));
    let metrics = Arc::new(RecordedMetrics::default());
    let dispatcher = OutboxDispatcher {
        outbox: outbox.clone(),
        crypto: Arc::new(crypto()),
        transport: Arc::new(
            PriorityTransport::new(vec![(100, Box::new(retry)), (50, Box::new(fallback.clone()))]).unwrap(),
        ),
        sender: Mailbox::new("verify@finds.team", None).unwrap(),
        clock,
        policy: DispatchPolicy::new(DispatchSettings {
            batch_size: 2,
            send_timeout: Duration::from_millis(500),
            lease_duration: Duration::from_secs(6),
            ..DispatchSettings::default()
        })
        .unwrap(),
        metrics: metrics.clone(),
        shutdown: CancellationToken::new(),
    };

    let started = Instant::now();
    assert_eq!(dispatcher.dispatch().await.unwrap(), 2);
    assert!(started.elapsed() < Duration::from_millis(1500));

    let messages = tokio::time::timeout(Duration::from_secs(5), relay).await.unwrap().unwrap().unwrap();
    assert_eq!(messages.len(), 2);
    for (id, message) in ids.iter().zip(&messages) {
        assert!(message.contains(&format!("<{id}@mail.invalid>")));
    }
    assert_eq!(metrics.outcomes(), [DispatchOutcome::Indeterminate, DispatchOutcome::Accepted]);
    let attempts = outbox.attempts();
    assert_eq!(attempts.iter().map(|attempt| attempt.id).collect::<Vec<_>>(), ids);
    let provider = MailProvider::unchecked_static("priority-pool");
    assert_eq!(attempts[0].result, DeliveryResult::Indeterminate { provider, failure: MailFailure::Timeout });
    assert!(matches!(attempts[1].result, DeliveryResult::Accepted { .. }));
    assert!(fallback.messages().is_empty());
    assert_eq!(dispatcher.dispatch().await.unwrap(), 0);
    assert_eq!(outbox.held_payloads(), 1);
}
