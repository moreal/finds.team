//! Mail providers in order of priority, with retries inside each and logs free of mail content.

use std::sync::Arc;

use adapter_notification::{DispatchMetrics, DispatchOutcome};
use async_trait::async_trait;
use mail::{
    DeliveryContext, DeliveryResult, ExpiringTransport, InvalidMail, MailAttempt, MailMessage, MailObserver,
    MailProvider, MailTransport, ObservedTransport, PriorityTransport, RetryPolicy, RetryTransport,
};
use mail_transports::{SesTransport, SmtpTransport, ses_client};

use crate::settings::{MailSettings, ProviderSettings};

struct DiscardTransport(MailProvider);

#[async_trait]
impl MailTransport for DiscardTransport {
    fn provider(&self) -> MailProvider {
        self.0.clone()
    }

    async fn send(&self, message: &MailMessage, _: &DeliveryContext) -> DeliveryResult {
        DeliveryResult::Accepted { provider: self.0.clone(), message_id: message.id.to_string() }
    }
}

pub async fn transport(settings: &MailSettings) -> Result<Arc<dyn MailTransport>, InvalidMail> {
    let mut providers: Vec<(i32, Box<dyn MailTransport>)> = Vec::new();
    match &settings.providers {
        ProviderSettings::Discard => {
            providers.push((0, Box::new(DiscardTransport(MailProvider::new("recording")?))));
        }
        ProviderSettings::Deliver { smtp, ses } => {
            if let Some((priority, config)) = smtp {
                providers.push((*priority, Box::new(SmtpTransport::new(config.clone())?)));
            }
            if let Some((priority, ses)) = ses {
                let client = ses_client(Some(&ses.region), None).await?;
                providers.push((*priority, Box::new(SesTransport::new(client, ses.configuration_set.clone())?)));
            }
        }
    }
    compose(providers, settings.retry)
}

fn compose(
    providers: Vec<(i32, Box<dyn MailTransport>)>,
    retry: RetryPolicy,
) -> Result<Arc<dyn MailTransport>, InvalidMail> {
    let reliable = providers.into_iter().map(|(priority, transport)| {
        let retrying = RetryTransport::new(ObservedTransport::new(transport, AttemptLog), retry);
        (priority, Box::new(retrying) as Box<dyn MailTransport>)
    });
    Ok(Arc::new(ExpiringTransport(PriorityTransport::new(reliable.collect())?)))
}

struct AttemptLog;

impl MailObserver for AttemptLog {
    fn observe(&self, attempt: &MailAttempt) {
        let correlation_id = attempt.context.correlation_id.map(|id| id.to_string());
        tracing::info!(
            message_id = %attempt.message_id,
            provider = attempt.provider.as_str(),
            result = attempt.result.name(),
            latency_ns = attempt.latency.as_nanos() as u64,
            attempt = attempt.context.attempt,
            purpose = attempt.context.purpose,
            correlation_id,
            "mail.delivery.attempt"
        );
    }
}

pub struct DispatchLog;

impl DispatchMetrics for DispatchLog {
    fn record(&self, outcome: DispatchOutcome) {
        tracing::info!(outcome = outcome.name(), "mail.dispatch");
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;
    use std::time::Duration;

    use mail::testing::ScriptedTransport;
    use mail::{MailContent, MailFailure, MailMessageId, Mailbox, Recipients};
    use uuid::Uuid;

    use super::*;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn every_attempt_is_logged_without_addresses_content_or_receipts() {
        let provider = |name: &str| MailProvider::new(name).unwrap();
        let unavailable = || DeliveryResult::Rejected {
            provider: provider("smtp"),
            failure: MailFailure::ServiceUnavailable,
            retryable: true,
        };
        let accepted = DeliveryResult::Accepted { provider: provider("ses"), message_id: "private-receipt".into() };
        let providers: Vec<(i32, Box<dyn MailTransport>)> = vec![
            (50, Box::new(ScriptedTransport::new(provider("ses"), [accepted]))),
            (100, Box::new(ScriptedTransport::new(provider("smtp"), [unavailable(), unavailable()]))),
        ];
        let retry = RetryPolicy::new(2, Duration::ZERO, Duration::ZERO, 0.0).unwrap();
        let mailbox = |address: &str| Mailbox::new(address, None).unwrap();
        let message = MailMessage::new(
            MailMessageId(Uuid::new_v4()),
            mailbox("private-sender@example.test"),
            Recipients::new(vec![mailbox("private-recipient@example.test")], vec![], vec![]).unwrap(),
            "private-subject".into(),
            MailContent::new(Some("private-body 19384217".into()), None).unwrap(),
            [],
            None,
        )
        .unwrap();
        let context = DeliveryContext {
            purpose: Some("RECOVERY".into()),
            correlation_id: Some(Uuid::new_v4()),
            ..DeliveryContext::default()
        };

        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let result = compose(providers, retry).unwrap().send(&message, &context).await;
        drop(guard);

        assert!(matches!(result, DeliveryResult::Accepted { .. }));
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let attempts: Vec<_> = log.lines().filter(|line| line.contains("mail.delivery.attempt")).collect();
        let expected = [("smtp", "RETRYABLE_REJECTED", 1), ("smtp", "RETRYABLE_REJECTED", 2), ("ses", "ACCEPTED", 1)];
        assert_eq!(attempts.len(), expected.len());
        for (line, (provider, result, attempt)) in attempts.iter().zip(expected) {
            assert!(line.contains(&format!("provider=\"{provider}\" result=\"{result}\"")), "{line}");
            assert!(line.contains(&format!("attempt={attempt} purpose=\"RECOVERY\"")), "{line}");
            assert!(line.contains(&message.id.to_string()));
            assert!(line.contains(&context.correlation_id.unwrap().to_string()));
        }
        assert!(!log.contains("private-") && !log.contains("19384217"), "{log}");
    }
}
