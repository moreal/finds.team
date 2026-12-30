use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mail::{
    DeliveryContext, DeliveryResult, MailContent, MailFailure, MailMessage, MailMessageId, MailProvider, MailTransport,
    Mailbox, Recipients,
};
use mail_parser::{AddressList, MessageParser};
use mail_transports::{SmtpConfig, SmtpCredentials, SmtpTls, SmtpTransport};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;

const SILENCE: &str = "silence";
const CLOSE: &str = "close";
const SHORT: Duration = Duration::from_millis(150);

type StepReply = (&'static str, &'static str);
type AuthenticationCase<'a> = (&'static str, Vec<StepReply>, Vec<&'a str>, DeliveryResult);

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

#[derive(Default)]
struct Transcript {
    commands: Vec<String>,
    content: Option<String>,
}

impl Transcript {
    fn has(&self, prefix: &str) -> bool {
        self.commands.iter().any(|command| command.starts_with(prefix))
    }
}

struct Peer {
    port: u16,
    transcript: JoinHandle<Transcript>,
    received: oneshot::Receiver<()>,
    root: Vec<u8>,
}

impl Peer {
    async fn start(tls: SmtpTls, scripted_replies: &[StepReply]) -> Self {
        let certificate = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
        let root = certificate.cert.der().to_vec();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let scripted_replies = scripted_replies.to_vec();
        let (notify, received) = oneshot::channel();
        let transcript = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut transcript = Transcript::default();
            let _ = serve(Box::new(tcp), acceptor, tls, &scripted_replies, &mut transcript, notify).await;
            transcript
        });
        Self { port, transcript, received, root }
    }

    async fn transcript(self) -> Transcript {
        tokio::time::timeout(Duration::from_secs(5), self.transcript).await.expect("peer stopped").unwrap()
    }
}

async fn serve(
    tcp: Box<dyn Io>,
    acceptor: TlsAcceptor,
    tls: SmtpTls,
    scripted_replies: &[StepReply],
    transcript: &mut Transcript,
    received: oneshot::Sender<()>,
) -> std::io::Result<()> {
    let mut received = Some(received);
    let mut stream: BufReader<Box<dyn Io>> = BufReader::new(match tls {
        SmtpTls::Implicit => Box::new(acceptor.accept(tcp).await?),
        _ => tcp,
    });
    let mut step = "connect".to_owned();
    loop {
        let scripted = scripted_replies.iter().find(|(prefix, _)| step.starts_with(prefix)).map(|(_, reply)| *reply);
        let reply = scripted.unwrap_or_else(|| match step.split([' ', ':']).next().unwrap() {
            "connect" => "220 ready",
            "EHLO" if tls == SmtpTls::Starttls => "250-localhost\r\n250 STARTTLS",
            "STARTTLS" => "220 go ahead\r\n250 injected",
            "DATA" => "354 send",
            "QUIT" => "221 bye",
            _ => "250 ok",
        });
        match reply {
            CLOSE => return Ok(()),
            SILENCE => {
                stream.read_to_end(&mut Vec::new()).await?;
                return Ok(());
            }
            _ => stream.write_all(format!("{reply}\r\n").as_bytes()).await?,
        }
        stream.flush().await?;
        if step == "STARTTLS" && reply.starts_with("220") {
            stream = BufReader::new(Box::new(acceptor.accept(stream.into_inner()).await?));
        }
        if step == "DATA" && reply.starts_with("354") {
            let mut content = String::new();
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await? == 0 {
                    return Ok(());
                }
                if line == ".\r\n" {
                    break;
                }
                content.push_str(line.strip_prefix('.').unwrap_or(&line));
            }
            transcript.content = Some(content);
            received.take().map(|received| received.send(()));
            step = ".".into();
            continue;
        }
        step.clear();
        if stream.read_line(&mut step).await? == 0 {
            return Ok(());
        }
        step.truncate(step.trim_end().len());
        transcript.commands.push(step.clone());
    }
}

fn config(peer: &Peer, tls: SmtpTls) -> SmtpConfig {
    SmtpConfig {
        host: if tls == SmtpTls::None { "127.0.0.1" } else { "localhost" }.into(),
        port: peer.port,
        tls,
        credentials: None,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
    }
}

fn mailbox(address: &str, name: Option<&str>) -> Mailbox {
    Mailbox::new(address, name.map(str::to_owned)).unwrap()
}

fn message_with(content: MailContent) -> MailMessage {
    MailMessage::new(
        MailMessageId("0fd1ca40-aaaa-4bbb-8ccc-000000000001".parse().unwrap()),
        mailbox("sender@example.test", Some("보내는 사람")),
        Recipients::new(
            vec![mailbox("to@example.test", Some("받는 사람"))],
            vec![mailbox("cc@example.test", None)],
            vec![mailbox("hidden@example.test", None)],
        )
        .unwrap(),
        "인증 코드를 확인하세요. 이 제목은 한 줄보다 길어서 여러 단어로 나뉩니다".into(),
        content,
        [],
        Some(mailbox("reply@example.test", Some("답장, \"담당자\""))),
    )
    .unwrap()
}

fn message() -> MailMessage {
    let html = "<p>인증 코드: <b>123456</b></p>";
    message_with(MailContent::new(Some("인증 코드: 123456".into()), Some(html.into())).unwrap())
}

async fn send(config: SmtpConfig) -> DeliveryResult {
    SmtpTransport::new(config).unwrap().send(&message(), &DeliveryContext::default()).await
}

fn accepted() -> DeliveryResult {
    let message_id = "<0fd1ca40-aaaa-4bbb-8ccc-000000000001@mail.invalid>".into();
    DeliveryResult::Accepted { provider: MailProvider::unchecked_static("smtp"), message_id }
}

fn rejected(failure: MailFailure, retryable: bool) -> DeliveryResult {
    DeliveryResult::Rejected { provider: MailProvider::unchecked_static("smtp"), failure, retryable }
}

fn indeterminate(failure: MailFailure) -> DeliveryResult {
    DeliveryResult::Indeterminate { provider: MailProvider::unchecked_static("smtp"), failure }
}

#[tokio::test]
async fn unicode_alternatives_reach_every_recipient_without_exposing_bcc() {
    let peer = Peer::start(SmtpTls::None, &[]).await;
    assert_eq!(send(config(&peer, SmtpTls::None)).await, accepted());
    let transcript = peer.transcript().await;
    assert!(transcript.commands[0].starts_with("EHLO "));
    assert_eq!(
        transcript.commands[1..],
        [
            "MAIL FROM:<sender@example.test>",
            "RCPT TO:<to@example.test>",
            "RCPT TO:<cc@example.test>",
            "RCPT TO:<hidden@example.test>",
            "DATA",
            "QUIT",
        ]
    );
    let content = transcript.content.unwrap();
    assert!(content.is_ascii() && content.lines().all(|line| line.len() <= 78));
    assert!(!content.contains("hidden@example.test"));
    let mime = MessageParser::default().parse(&content).unwrap();
    let only = |addresses: Option<AddressList>| {
        let address = addresses.unwrap().first().unwrap();
        (address.address().unwrap().to_owned(), address.name().map(str::to_owned))
    };
    assert_eq!(only(mime.from()), ("sender@example.test".into(), Some("보내는 사람".into())));
    assert_eq!(only(mime.to()), ("to@example.test".into(), Some("받는 사람".into())));
    assert_eq!(only(mime.cc()), ("cc@example.test".into(), None));
    assert_eq!(only(mime.reply_to()), ("reply@example.test".into(), Some("답장, \"담당자\"".into())));
    assert_eq!(mime.subject(), Some(message().subject()));
    assert_eq!(mime.message_id(), Some("0fd1ca40-aaaa-4bbb-8ccc-000000000001@mail.invalid"));
    assert!(mime.date().is_some());
    assert!(mime.is_content_type("multipart", "alternative"));
    assert_eq!((mime.text_body().len(), mime.html_body().len()), (1, 1));
    assert_eq!(mime.body_text(0).as_deref(), message().content.text());
    assert_eq!(mime.body_html(0).as_deref(), message().content.html());
}

#[tokio::test]
async fn a_single_alternative_is_not_wrapped_and_leading_dots_survive() {
    for (text, html) in [(Some(".hidden\r\n..\r\nend"), None), (None, Some("<p>.</p>"))] {
        let peer = Peer::start(SmtpTls::None, &[]).await;
        let transport = SmtpTransport::new(config(&peer, SmtpTls::None)).unwrap();
        let message = message_with(MailContent::new(text.map(str::to_owned), html.map(str::to_owned)).unwrap());
        assert_eq!(transport.send(&message, &DeliveryContext::default()).await, accepted());
        let content = peer.transcript().await.content.unwrap();
        let mime = MessageParser::default().parse(&content).unwrap();
        let kind = mime.content_type().unwrap();
        assert_eq!((kind.ctype(), kind.subtype()), ("text", Some(if text.is_some() { "plain" } else { "html" })));
        assert_eq!(kind.attribute("charset").map(str::to_ascii_lowercase).as_deref(), Some("utf-8"));
        let body = if text.is_some() { mime.body_text(0) } else { mime.body_html(0) };
        assert_eq!(body.unwrap().trim_end(), text.or(html).unwrap());
    }
}

#[tokio::test]
async fn failures_before_data_are_definite_rejections() {
    use MailFailure::*;
    const CC: &str = "RCPT TO:<cc@";
    let cases: &[(&[StepReply], MailFailure, bool)] = &[
        (&[("connect", "421 busy")], ServiceUnavailable, true),
        (&[("connect", "554 no service")], InvalidMessage, false),
        (&[("connect", "250 odd")], Unknown, false),
        (&[("connect", "nonsense")], Unknown, false),
        (&[("connect", CLOSE)], Unknown, false),
        (&[("connect", SILENCE)], Timeout, true),
        (&[("EHLO", "502 unknown"), ("HELO", "421 busy")], ServiceUnavailable, true),
        (&[("MAIL", "451 later")], ServiceUnavailable, true),
        (&[("MAIL", "550 denied")], InvalidMessage, false),
        (&[("MAIL", SILENCE)], Timeout, true),
        (&[(CC, "550 no mailbox")], InvalidRecipient, false),
        (&[(CC, "450 busy")], InvalidRecipient, true),
        (&[(CC, "450 busy"), ("RCPT TO:<hidden@", "550 no mailbox")], InvalidRecipient, false),
        (&[(CC, "354 odd")], InvalidRecipient, true),
        (&[(CC, "550 no mailbox"), ("RCPT TO:<hidden@", SILENCE)], Timeout, true),
    ];
    for (scripted_replies, failure, retryable) in cases {
        let peer = Peer::start(SmtpTls::None, scripted_replies).await;
        let silent = scripted_replies.iter().any(|(_, reply)| *reply == SILENCE);
        let read_timeout = if silent { SHORT } else { Duration::from_secs(5) };
        let result = send(SmtpConfig { read_timeout, ..config(&peer, SmtpTls::None) }).await;
        assert_eq!(result, rejected(*failure, *retryable), "{scripted_replies:?}");
        assert!(!peer.transcript().await.has("DATA"), "{scripted_replies:?}");
    }
}

#[tokio::test]
async fn after_data_only_an_explicit_negative_reply_is_a_rejection() {
    use MailFailure::*;
    for (step, reply, expected) in [
        ("DATA", "451 later", rejected(ServiceUnavailable, true)),
        ("DATA", "554 no", rejected(InvalidMessage, false)),
        ("DATA", "250 odd", indeterminate(Unknown)),
        ("DATA", CLOSE, indeterminate(Unknown)),
        ("DATA", SILENCE, indeterminate(Timeout)),
        (".", "451 later", rejected(ServiceUnavailable, true)),
        (".", "554 spam", rejected(InvalidMessage, false)),
        (".", "251 odd", indeterminate(Unknown)),
        (".", "250", accepted()),
        (".", "250-queued\r\n250 as 1", accepted()),
        (".", CLOSE, indeterminate(Unknown)),
        (".", SILENCE, indeterminate(Timeout)),
        ("QUIT", CLOSE, accepted()),
        ("QUIT", SILENCE, accepted()),
    ] {
        let peer = Peer::start(SmtpTls::None, &[(step, reply)]).await;
        let read_timeout = if reply == SILENCE { SHORT } else { Duration::from_secs(5) };
        let result = send(SmtpConfig { read_timeout, ..config(&peer, SmtpTls::None) }).await;
        assert_eq!(result, expected, "{step} {reply}");
        assert_eq!(peer.transcript().await.content.is_some(), step != "DATA", "{step} {reply}");
    }
}

#[tokio::test]
async fn an_unreachable_relay_is_a_retryable_network_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = SmtpConfig {
        host: "127.0.0.1".into(),
        port,
        tls: SmtpTls::None,
        credentials: None,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
    };
    assert_eq!(send(config).await, rejected(MailFailure::Network, true));
}

#[tokio::test]
async fn hello_falls_back_when_the_extended_greeting_is_unsupported() {
    let peer = Peer::start(SmtpTls::None, &[("EHLO", "502 unknown")]).await;
    assert_eq!(send(config(&peer, SmtpTls::None)).await, accepted());
    assert!(peer.transcript().await.commands[1].starts_with("HELO "));
}

#[tokio::test]
async fn login_is_preferred_and_refused_authentication_is_permanent() {
    let user = STANDARD.encode("사용자");
    let password = STANDARD.encode("secret");
    let plain = format!("AUTH PLAIN {}", STANDARD.encode("사용자\0사용자\0secret"));
    let login = ["AUTH LOGIN", &user, &password];
    let user_step: &'static str = Box::leak(user.clone().into_boxed_str());
    let password_step: &'static str = Box::leak(password.clone().into_boxed_str());
    let dialogue = [("AUTH LOGIN", "334 VXNlcm5hbWU6"), (user_step, "334 UGFzc3dvcmQ6"), (password_step, "235 ok")];
    let refused = rejected(MailFailure::Authentication, false);
    let cases: Vec<AuthenticationCase> = vec![
        ("250 AUTH PLAIN LOGIN", dialogue.to_vec(), login.to_vec(), accepted()),
        ("250 AUTH=LOGIN", dialogue.to_vec(), login.to_vec(), accepted()),
        ("250 AUTH PLAIN", vec![("AUTH PLAIN", "235 ok")], vec![&plain], accepted()),
        ("250 AUTH PLAIN", vec![("AUTH PLAIN", "535 no")], vec![&plain], refused.clone()),
        ("250 AUTH PLAIN", vec![("AUTH PLAIN", "454 later")], vec![&plain], refused.clone()),
        ("250 AUTH PLAIN", vec![("AUTH PLAIN", CLOSE)], vec![&plain], refused.clone()),
        ("250 AUTH LOGIN", vec![dialogue[0], dialogue[1], (password_step, "535 no")], login.to_vec(), refused.clone()),
        ("250 AUTH DIGEST-MD5 NTLM", vec![], vec![], refused.clone()),
        ("250 OK", vec![], vec![], accepted()),
    ];
    for (capability, mut scripted_replies, exchange, expected) in cases {
        let greeting: &'static str = Box::leak(format!("250-localhost\r\n{capability}").into_boxed_str());
        scripted_replies.push(("EHLO", greeting));
        let peer = Peer::start(SmtpTls::None, &scripted_replies).await;
        let credentials = Some(SmtpCredentials { username: "사용자".into(), password: "secret".into() });
        let result = send(SmtpConfig { credentials, ..config(&peer, SmtpTls::None) }).await;
        assert_eq!(result, expected, "{capability} {scripted_replies:?}");
        let transcript = peer.transcript().await;
        assert_eq!(transcript.commands[1..][..exchange.len()], exchange, "{capability}");
        assert_eq!(transcript.has("MAIL"), result == accepted(), "{capability}");
    }
}

#[tokio::test]
async fn tls_is_required_and_verifies_the_certificate_and_host_name() {
    for tls in [SmtpTls::Starttls, SmtpTls::Implicit] {
        let send_trusting = async |host: &str, trusted: bool| {
            let peer = Peer::start(tls, &[]).await;
            let config = SmtpConfig { host: host.into(), ..config(&peer, tls) };
            let roots = if trusted { vec![peer.root.clone()] } else { vec![] };
            let transport = SmtpTransport::with_extra_roots(config, &roots).unwrap();
            let result = transport.send(&message(), &DeliveryContext::default()).await;
            (result, peer.transcript().await)
        };
        let (result, transcript) = send_trusting("localhost", true).await;
        assert_eq!(result, accepted(), "{tls:?}");
        assert!(transcript.content.is_some());
        let greetings = transcript.commands.iter().filter(|command| command.starts_with("EHLO")).count();
        assert_eq!(greetings, if tls == SmtpTls::Starttls { 2 } else { 1 });
        for (host, trusted) in [("127.0.0.1", true), ("localhost", false)] {
            let (result, transcript) = send_trusting(host, trusted).await;
            assert_eq!(result, rejected(MailFailure::Network, true), "{tls:?} {host}");
            assert!(!transcript.has("MAIL"));
        }
    }
}

#[tokio::test]
async fn missing_or_refused_starttls_never_falls_back_to_plaintext() {
    let credentials = Some(SmtpCredentials { username: "user".into(), password: "secret".into() });
    for (step, reply, expected) in [
        ("EHLO", "250-localhost\r\n250 AUTH PLAIN", rejected(MailFailure::Unknown, false)),
        ("STARTTLS", "454 later", rejected(MailFailure::ServiceUnavailable, true)),
        ("STARTTLS", "502 no", rejected(MailFailure::InvalidMessage, false)),
    ] {
        let peer = Peer::start(SmtpTls::Starttls, &[(step, reply)]).await;
        let credentials = credentials.clone();
        assert_eq!(send(SmtpConfig { credentials, ..config(&peer, SmtpTls::Starttls) }).await, expected);
        let transcript = peer.transcript().await;
        assert!(!transcript.has("AUTH") && !transcript.has("MAIL"), "{step} {reply}");
    }
}

#[tokio::test]
async fn dropping_a_send_closes_the_submitted_connection() {
    let mut peer = Peer::start(SmtpTls::None, &[(".", SILENCE)]).await;
    let sending = tokio::spawn(send(config(&peer, SmtpTls::None)));
    (&mut peer.received).await.unwrap();
    let cancelled = Instant::now();
    sending.abort();
    assert!(sending.await.unwrap_err().is_cancelled());
    assert!(peer.transcript().await.content.is_some());
    assert!(cancelled.elapsed() < Duration::from_secs(1));
}
