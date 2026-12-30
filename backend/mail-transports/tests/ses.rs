use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_sdk_sesv2::config::retry::RetryConfig;
use aws_sdk_sesv2::config::timeout::TimeoutConfig;
use aws_sdk_sesv2::config::{BehaviorVersion, Credentials, Region};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mail::{
    DeliveryContext, DeliveryResult, MailContent, MailFailure, MailMessage, MailMessageId, MailProvider, MailTransport,
    Mailbox, Recipients,
};
use mail_transports::{SesClient, SesTransport, ses_client};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy)]
enum Answer {
    Reply(u16, &'static str, &'static str),
    Close,
    Truncated,
    Silence,
}

const ACCEPT: Answer = Answer::Reply(200, "", r#"{"MessageId":"ses-receipt"}"#);

struct FakeSes {
    endpoint: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeSes {
    async fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, answer, recorded.clone()));
            }
        });
        Self { endpoint, requests }
    }

    fn client(&self) -> SesClient {
        let config = aws_sdk_sesv2::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("ap-northeast-2"))
            .endpoint_url(&self.endpoint)
            .credentials_provider(Credentials::new(
                "unique-private-access",
                "unique-private-secret",
                None,
                None,
                "test",
            ))
            .http_client(aws_smithy_http_client::Builder::new().build_http())
            .retry_config(RetryConfig::standard().with_max_attempts(3).with_initial_backoff(Duration::from_millis(1)))
            .timeout_config(TimeoutConfig::builder().operation_timeout(Duration::from_millis(400)).build())
            .build();
        SesClient::from_conf(config)
    }

    fn transport(&self) -> SesTransport {
        SesTransport::new(self.client(), Some("transactional".into())).unwrap()
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

async fn serve(stream: TcpStream, answer: Answer, requests: Arc<Mutex<Vec<Value>>>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let mut length = 0;
        let mut target = String::new();
        if stream.read_line(&mut target).await? == 0 {
            return Ok(());
        }
        assert!(target.starts_with("POST /v2/email/outbound-emails "));
        loop {
            let mut header = String::new();
            stream.read_line(&mut header).await?;
            if header == "\r\n" {
                break;
            }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        requests.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
        let (status, code, body) = match answer {
            Answer::Reply(status, code, body) => (status, code, body),
            Answer::Close => return Ok(()),
            Answer::Truncated => return stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n{").await,
            Answer::Silence => std::future::pending().await,
        };
        let length = body.len();
        let head = format!(
            "HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\
             x-amzn-errortype: {code}\r\nretry-after: 0\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body.as_bytes()).await?;
    }
}

fn mailbox(address: &str, name: Option<&str>) -> Mailbox {
    Mailbox::new(address, name.map(str::to_owned)).unwrap()
}

fn message(content: MailContent, tags: &[&str], reply_to: Option<Mailbox>) -> MailMessage {
    MailMessage::new(
        MailMessageId("0fd1ca40-aaaa-4bbb-8ccc-000000000001".parse().unwrap()),
        mailbox("unique-private-sender@example.test", Some("보내는 사람")),
        Recipients::new(
            vec![mailbox("unique-private-recipient@example.test", Some("받는 사람은 한 단어보다 긴 이름을 씁니다"))],
            vec![mailbox("cc@example.test", Some("a \"quoted\" \\ name"))],
            vec![mailbox("hidden@example.test", None)],
        )
        .unwrap(),
        "unique-private-subject 인증".into(),
        content,
        tags.iter().map(|tag| (*tag).to_owned()),
        reply_to,
    )
    .unwrap()
}

fn text() -> MailContent {
    MailContent::new(Some("unique-private-body OTP-987654".into()), None).unwrap()
}

fn rejected(failure: MailFailure, retryable: bool) -> DeliveryResult {
    DeliveryResult::Rejected { provider: MailProvider::unchecked_static("ses"), failure, retryable }
}

fn indeterminate(failure: MailFailure) -> DeliveryResult {
    DeliveryResult::Indeterminate { provider: MailProvider::unchecked_static("ses"), failure }
}

fn decoded(encoded: &str) -> (String, String) {
    assert!(encoded.is_ascii());
    let (name, address) = encoded.rsplit_once(" <").unwrap();
    let words = name.split(' ').map(|word| {
        assert!(word.len() <= 75);
        STANDARD.decode(word.strip_prefix("=?UTF-8?B?").unwrap().strip_suffix("?=").unwrap()).unwrap()
    });
    let name = words.map(|word| String::from_utf8(word).unwrap()).collect();
    (name, address.trim_end_matches('>').to_owned())
}

#[tokio::test]
async fn every_attempt_carries_alternatives_mailboxes_and_the_stable_id() {
    let ses = FakeSes::start(ACCEPT).await;
    let transport = ses.transport();
    let content = MailContent::new(Some("인증 코드: 123456".into()), Some("<p>인증</p>".into())).unwrap();
    let message = message(content, &["ENROLLMENT"], Some(mailbox("reply@example.test", Some("답장 담당자"))));
    let accepted = DeliveryResult::Accepted { provider: transport.provider(), message_id: "ses-receipt".into() };
    for _ in 0..2 {
        assert_eq!(transport.send(&message, &DeliveryContext::default()).await, accepted);
    }
    let requests = ses.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let address = |pointer: &str| request.pointer(pointer).unwrap().as_str().unwrap().to_owned();
        let named = |name: &str, address: &str| (name.to_owned(), address.to_owned());
        assert_eq!(decoded(&address("/FromEmailAddress")), named("보내는 사람", "unique-private-sender@example.test"));
        assert_eq!(
            decoded(&address("/Destination/ToAddresses/0")),
            named("받는 사람은 한 단어보다 긴 이름을 씁니다", "unique-private-recipient@example.test")
        );
        assert_eq!(address("/Destination/CcAddresses/0"), r#""a \"quoted\" \\ name" <cc@example.test>"#);
        assert_eq!(address("/Destination/BccAddresses/0"), "hidden@example.test");
        assert_eq!(decoded(&address("/ReplyToAddresses/0")), named("답장 담당자", "reply@example.test"));
        assert_eq!(request["ConfigurationSetName"], "transactional");
        let utf8 = |data: &str| json!({ "Data": data, "Charset": "UTF-8" });
        assert_eq!(
            request["Content"]["Simple"],
            json!({
                "Subject": utf8("unique-private-subject 인증"),
                "Body": { "Text": utf8("인증 코드: 123456"), "Html": utf8("<p>인증</p>") },
            })
        );
        assert_eq!(
            request["EmailTags"],
            json!([
                { "Name": "mail-message-id", "Value": "0fd1ca40-aaaa-4bbb-8ccc-000000000001" },
                { "Name": "ENROLLMENT", "Value": "true" },
            ])
        );
    }
}

#[tokio::test]
async fn absent_alternatives_and_optional_fields_are_omitted() {
    let ses = FakeSes::start(ACCEPT).await;
    let transport = SesTransport::new(ses.client(), None).unwrap();
    let html = MailContent::new(None, Some("<p>HTML</p>".into())).unwrap();
    for content in [text(), html] {
        transport.send(&message(content, &[], None), &DeliveryContext::default()).await;
    }
    let requests = ses.requests();
    let body = |index: usize| requests[index]["Content"]["Simple"]["Body"].as_object().unwrap();
    assert!(body(0).contains_key("Text") && !body(0).contains_key("Html"));
    assert!(body(1).contains_key("Html") && !body(1).contains_key("Text"));
    for request in &requests {
        assert!(request.get("ConfigurationSetName").is_none() && request.get("ReplyToAddresses").is_none());
    }
}

#[tokio::test]
async fn one_wire_attempt_is_made_and_only_definite_refusals_are_rejections() {
    use MailFailure::*;
    let refusal = |status, code| Answer::Reply(status, code, r#"{"message":"unique-private-response"}"#);
    for (answer, expected) in [
        (refusal(429, "TooManyRequestsException"), rejected(Throttled, true)),
        (refusal(400, "ThrottlingException"), rejected(Throttled, true)),
        (refusal(503, "ServiceUnavailable"), rejected(ServiceUnavailable, true)),
        (refusal(400, "MessageRejected"), rejected(InvalidMessage, false)),
        (refusal(400, "BadRequestException"), rejected(InvalidMessage, false)),
        (refusal(403, "AccessDeniedException"), rejected(Authentication, false)),
        (refusal(403, "UnrecognizedClientException"), rejected(Authentication, false)),
        (refusal(500, "InternalFailure"), indeterminate(ServiceUnavailable)),
        (refusal(400, "AccountSuspendedException"), indeterminate(Unknown)),
        (refusal(408, "Unheard"), indeterminate(Unknown)),
        (Answer::Close, indeterminate(Network)),
        (Answer::Truncated, indeterminate(Network)),
        (Answer::Silence, indeterminate(Timeout)),
        (Answer::Reply(200, "", "{}"), indeterminate(Unknown)),
        (Answer::Reply(200, "", r#"{"MessageId":""}"#), indeterminate(Unknown)),
        (Answer::Reply(200, "", r#"{"MessageId":"private\nresponse"}"#), indeterminate(Unknown)),
        (Answer::Reply(200, "", "not json"), indeterminate(Unknown)),
    ] {
        let ses = FakeSes::start(answer).await;
        let result = ses.transport().send(&message(text(), &[], None), &DeliveryContext::default()).await;
        assert_eq!(result, expected);
        assert_eq!(ses.requests().len(), 1, "{expected:?} must not be repeated");
        assert!(!format!("{result:?}").contains("private"));
    }
}

#[tokio::test]
async fn invalid_tags_are_refused_without_a_request() {
    let ses = FakeSes::start(ACCEPT).await;
    let transport = ses.transport();
    for tag in ["mail-message-id", "한글", "invalid.tag", &"a".repeat(257)] {
        let result = transport.send(&message(text(), &[tag], None), &DeliveryContext::default()).await;
        assert_eq!(result, rejected(MailFailure::InvalidMessage, false));
    }
    assert!(ses.requests().is_empty());
}

#[tokio::test]
async fn invalid_settings_are_rejected_without_echoing_them() {
    let ses = FakeSes::start(ACCEPT).await;
    for name in ["", "private\nconfiguration", &"a".repeat(65)] {
        let error = SesTransport::new(ses.client(), Some(name.into())).unwrap_err();
        assert!(!error.to_string().contains("private"));
    }
    for region in ["", "seoul", "secret region", "private\nregion", "ap--2", "AP-northeast-2"] {
        assert!(!ses_client(Some(region), None).await.unwrap_err().to_string().contains("private"));
    }
    let client = ses_client(Some("ap-northeast-2"), Some("http://127.0.0.1:1")).await.unwrap();
    assert_eq!(client.config().region().map(AsRef::as_ref), Some("ap-northeast-2"));
    assert!(!format!("{:?}", ses.transport()).contains("transactional"));
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        Write::write(&mut *self.0.lock().unwrap(), bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn trace_logging_never_exposes_requests_credentials_or_responses() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let ses = FakeSes::start(Answer::Reply(400, "MessageRejected", r#"{"message":"unique-private-response"}"#)).await;
    let result = ses.transport().send(&message(text(), &[], None), &DeliveryContext::default()).await;
    assert_eq!(result, rejected(MailFailure::InvalidMessage, false));
    tracing::debug!("unrelated logging retained");
    let output = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(output.contains("unrelated logging retained"));
    assert!(!output.contains("unique-private") && !output.contains("OTP-987654"));
}
