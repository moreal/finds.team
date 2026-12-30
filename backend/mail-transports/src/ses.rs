use std::error::Error;
use std::{fmt, io};

use async_trait::async_trait;
use aws_config::{BehaviorVersion, Region};
use aws_sdk_sesv2::Client;
use aws_sdk_sesv2::config::retry::RetryConfig;
use aws_sdk_sesv2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::operation::send_email::SendEmailError;
use aws_sdk_sesv2::operation::send_email::builders::SendEmailFluentBuilder;
use aws_sdk_sesv2::types::{Body, Content, Destination, EmailContent, Message, MessageTag};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mail::{
    DeliveryContext, DeliveryResult, InvalidMail, MailFailure, MailMessage, MailProvider, MailTransport, Mailbox,
};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::require;

const MESSAGE_ID_TAG: &str = "mail-message-id";

/// Uses the default AWS credential chain. Without a region or endpoint, the AWS environment decides.
pub async fn ses_client(region: Option<&str>, endpoint: Option<&str>) -> Result<Client, InvalidMail> {
    require(region.is_none_or(valid_region), "Invalid SES region")?;
    let http = aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https();
    let mut loader = aws_config::defaults(BehaviorVersion::latest()).http_client(http);
    if let Some(region) = region {
        loader = loader.region(Region::new(region.to_owned()));
    }
    if let Some(endpoint) = endpoint {
        loader = loader.endpoint_url(endpoint);
    }
    Ok(Client::new(&loader.load().await))
}

fn valid_region(region: &str) -> bool {
    region.contains('-')
        && region
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// The characters SES allows in configuration set names and tags.
fn valid_name(name: &str, max_length: usize) -> bool {
    (1..=max_length).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Tags every message with its ID as `mail-message-id`. SES correlates by that tag but does not
/// deduplicate. A message tag outside `[A-Za-z0-9_-]{1,256}` is rejected without sending.
pub struct SesTransport {
    client: Client,
    configuration_set: Option<String>,
}

impl SesTransport {
    /// The client's own retries are disabled: they could repeat a message SES already accepted.
    pub fn new(client: Client, configuration_set: Option<String>) -> Result<Self, InvalidMail> {
        require(configuration_set.as_deref().is_none_or(|name| valid_name(name, 64)), "Invalid SES configuration set")?;
        let config = client.config().to_builder().retry_config(RetryConfig::disabled()).build();
        Ok(Self { client: Client::from_conf(config), configuration_set })
    }

    fn request(&self, message: &MailMessage) -> Option<SendEmailFluentBuilder> {
        let addresses = |mailboxes: &[Mailbox]| Some(mailboxes.iter().map(address).collect());
        let body = Body::builder()
            .set_text(message.content.text().map(utf8).transpose().ok()?)
            .set_html(message.content.html().map(utf8).transpose().ok()?)
            .build();
        let content = Message::builder().subject(utf8(message.subject()).ok()?).body(body).build();
        let destination = Destination::builder()
            .set_to_addresses(addresses(message.recipients.to()))
            .set_cc_addresses(addresses(message.recipients.cc()))
            .set_bcc_addresses(addresses(message.recipients.bcc()))
            .build();
        let mut request = self
            .client
            .send_email()
            .from_email_address(address(&message.from))
            .destination(destination)
            .set_reply_to_addresses(message.reply_to.as_ref().map(|reply_to| vec![address(reply_to)]))
            .set_configuration_set_name(self.configuration_set.clone())
            .content(EmailContent::builder().simple(content).build())
            .email_tags(tag(MESSAGE_ID_TAG, &message.id.to_string()).ok()?);
        for name in message.tags() {
            if name == MESSAGE_ID_TAG || !valid_name(name, 256) {
                return None;
            }
            request = request.email_tags(tag(name, "true").ok()?);
        }
        Some(request)
    }
}

type BuildResult<T> = Result<T, aws_sdk_sesv2::error::BuildError>;

fn utf8(value: &str) -> BuildResult<Content> {
    Content::builder().data(value).charset("UTF-8").build()
}

fn tag(name: &str, value: &str) -> BuildResult<MessageTag> {
    MessageTag::builder().name(name).value(value).build()
}

/// SES requires ASCII header syntax, so other display names become RFC 2047 encoded words, each at
/// most 75 characters long.
fn address(mailbox: &Mailbox) -> String {
    const ENCODED_WORD_BYTES: usize = 45;
    let address = mailbox.address();
    let Some(name) = mailbox.name() else { return address.to_owned() };
    if name.is_ascii() {
        return format!("\"{}\" <{address}>", name.replace('\\', "\\\\").replace('"', "\\\""));
    }
    let mut encoded = String::new();
    let mut rest = name;
    while !rest.is_empty() {
        let (word, tail) = rest.split_at(rest.floor_char_boundary(ENCODED_WORD_BYTES));
        encoded.push_str(&format!("=?UTF-8?B?{}?= ", STANDARD.encode(word)));
        rest = tail;
    }
    format!("{encoded}<{address}>")
}

fn has_io_cause(error: &(dyn Error + 'static)) -> bool {
    error.is::<io::Error>() || error.source().is_some_and(has_io_cause)
}

fn classify<R: fmt::Debug + 'static>(provider: MailProvider, error: &SdkError<SendEmailError, R>) -> DeliveryResult {
    use MailFailure::*;
    let rejected = |failure, retryable| DeliveryResult::Rejected { provider: provider.clone(), failure, retryable };
    let indeterminate = |failure| DeliveryResult::Indeterminate { provider: provider.clone(), failure };
    match error {
        SdkError::ServiceError(service) => match (service.err(), service.err().code()) {
            (SendEmailError::TooManyRequestsException(_), _) | (_, Some("ThrottlingException")) => {
                rejected(Throttled, true)
            }
            (_, Some("ServiceUnavailable")) => rejected(ServiceUnavailable, true),
            (SendEmailError::MessageRejected(_) | SendEmailError::BadRequestException(_), _) => {
                rejected(InvalidMessage, false)
            }
            (
                _,
                Some(
                    "AccessDeniedException" | "NotAuthorized" | "InvalidClientTokenId" | "UnrecognizedClientException",
                ),
            ) => rejected(Authentication, false),
            (_, Some("InternalFailure")) => indeterminate(ServiceUnavailable),
            _ => indeterminate(Unknown),
        },
        SdkError::TimeoutError(_) => indeterminate(Timeout),
        SdkError::DispatchFailure(failure) if failure.is_timeout() => indeterminate(Timeout),
        // The connector reports a connection closed before the response as `other` with a kind.
        SdkError::DispatchFailure(failure) if failure.is_io() || failure.as_other().is_some() => indeterminate(Network),
        SdkError::ResponseError(_) if has_io_cause(error) => indeterminate(Network),
        _ => indeterminate(Unknown),
    }
}

impl fmt::Debug for SesTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SesTransport(<redacted>)")
    }
}

#[async_trait]
impl MailTransport for SesTransport {
    fn provider(&self) -> MailProvider {
        MailProvider::unchecked_static("ses")
    }

    async fn send(&self, message: &MailMessage, _: &DeliveryContext) -> DeliveryResult {
        let provider = self.provider();
        let Some(request) = self.request(message) else {
            return DeliveryResult::Rejected { provider, failure: MailFailure::InvalidMessage, retryable: false };
        };
        // The SDK traces requests and responses, which hold recipients and codes.
        match request.send().with_subscriber(NoSubscriber::default()).await {
            Ok(response) => DeliveryResult::from_receipt(provider, response.message_id()),
            Err(error) => classify(provider, &error),
        }
    }
}
