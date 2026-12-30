use finds_application::ports::{MailPayloadMetadata, VerificationCode, VerificationPurpose};
use finds_application::wire::{put_utf, take_utf};
use finds_domain::Invalid;
use finds_domain::identity::EmailAddress;
use mail::{InvalidMail, MailContent, MailMessage, Mailbox, Recipients};
use zeroize::Zeroizing;

const VERSION: [u8; 4] = 1i32.to_be_bytes();
const UNREADABLE: InvalidMail = InvalidMail("Invalid verification mail payload");

pub(crate) fn encode(recipient: &EmailAddress, code: &VerificationCode) -> Result<Zeroizing<Vec<u8>>, Invalid> {
    // Sized up front: growing would leave an unwiped copy behind.
    let framed_length = VERSION.len() + 2 + recipient.value().len() + 2 + code.as_str().len();
    let mut payload = Zeroizing::new(Vec::with_capacity(framed_length));
    payload.extend(VERSION);
    put_utf(&mut payload, recipient.value())?;
    put_utf(&mut payload, code.as_str())?;
    Ok(payload)
}

fn decode(payload: &[u8]) -> Option<(Mailbox, VerificationCode)> {
    let mut input = payload.strip_prefix(&VERSION)?;
    let recipient = Mailbox::new(take_utf(&mut input)?, None).ok()?;
    let code = VerificationCode::new(&Zeroizing::new(take_utf(&mut input)?)).ok()?;
    input.is_empty().then_some((recipient, code))
}

pub(crate) fn render(
    metadata: &MailPayloadMetadata,
    payload: &[u8],
    sender: &Mailbox,
) -> Result<MailMessage, InvalidMail> {
    let (recipient, code) = decode(payload).ok_or(UNREADABLE)?;
    let code = code.as_str();
    let expiry = metadata.expires_at;
    let label = match metadata.purpose {
        VerificationPurpose::Enrollment => "이메일 인증",
        VerificationPurpose::Recovery => "계정 복구 인증",
    };
    let text = format!(
        "{label} 코드: {code}\n이 코드는 {expiry} (UTC)까지 사용할 수 있습니다.\n\
         직접 요청한 화면에서만 입력하세요. 요청하지 않았다면 이 메일을 무시하세요."
    );
    let html = format!(
        "<html lang=\"ko\"><body><p>{label} 코드: <strong>{code}</strong></p>\
         <p>이 코드는 <time>{expiry}</time> (UTC)까지 사용할 수 있습니다.</p>\
         <p>직접 요청한 화면에서만 입력하세요. 요청하지 않았다면 이 메일을 무시하세요.</p></body></html>"
    );
    MailMessage::new(
        metadata.id,
        sender.clone(),
        Recipients::new(vec![recipient], vec![], vec![])?,
        format!("[finds.team] {label} 코드"),
        MailContent::new(Some(text), Some(html))?,
        [metadata.purpose.name().to_owned()],
        None,
    )
}

#[cfg(test)]
mod tests {
    use mail::MailMessageId;

    use super::*;

    fn metadata(purpose: VerificationPurpose) -> MailPayloadMetadata {
        MailPayloadMetadata {
            id: MailMessageId("0fd1ca40-aaaa-4bbb-8ccc-000000000001".parse().unwrap()),
            purpose,
            expires_at: "2026-09-23T01:12:03Z".parse().unwrap(),
            correlation_id: uuid::Uuid::nil(),
        }
    }

    fn payload() -> Zeroizing<Vec<u8>> {
        encode(&EmailAddress::new("private@example.test").unwrap(), &VerificationCode::new("01234567").unwrap())
            .unwrap()
    }

    #[test]
    fn payload_layout_is_stable_and_malformed_payloads_are_refused() {
        let payload = payload();
        assert_eq!(payload.as_slice(), b"\0\0\0\x01\0\x14private@example.test\0\x0801234567");
        assert_eq!(payload.len(), payload.capacity());
        let sender = Mailbox::new("verify@finds.team", None).unwrap();
        let mut trailing = payload.to_vec();
        trailing.push(0);
        let mut version = payload.to_vec();
        version[3] = 2;
        for malformed in [&trailing, &version, &payload[..payload.len() - 1], &[][..]] {
            assert_eq!(render(&metadata(VerificationPurpose::Recovery), malformed, &sender), Err(UNREADABLE));
        }
    }

    #[test]
    fn templates_name_the_purpose_code_and_expiry_without_mentioning_an_account() {
        let sender = Mailbox::new("verify@finds.team", Some("finds.team".into())).unwrap();
        for (purpose, label) in
            [(VerificationPurpose::Enrollment, "이메일 인증"), (VerificationPurpose::Recovery, "계정 복구 인증")]
        {
            let mail = render(&metadata(purpose), &payload(), &sender).unwrap();
            assert_eq!(mail.id, metadata(purpose).id);
            assert_eq!(mail.from, sender);
            assert_eq!(mail.recipients.all().map(Mailbox::address).collect::<Vec<_>>(), ["private@example.test"]);
            assert_eq!(mail.subject(), format!("[finds.team] {label} 코드"));
            assert_eq!(mail.tags().iter().collect::<Vec<_>>(), [purpose.name()]);
            assert_eq!(
                mail.content.text().unwrap(),
                [
                    &format!("{label} 코드: 01234567"),
                    "이 코드는 2026-09-23T01:12:03Z (UTC)까지 사용할 수 있습니다.",
                    "직접 요청한 화면에서만 입력하세요. 요청하지 않았다면 이 메일을 무시하세요.",
                ]
                .join("\n")
            );
            assert_eq!(
                mail.content.html().unwrap(),
                [
                    "<html lang=\"ko\"><body>",
                    &format!("<p>{label} 코드: <strong>01234567</strong></p>"),
                    "<p>이 코드는 <time>2026-09-23T01:12:03Z</time> (UTC)까지 사용할 수 있습니다.</p>",
                    "<p>직접 요청한 화면에서만 입력하세요. 요청하지 않았다면 이 메일을 무시하세요.</p>",
                    "</body></html>",
                ]
                .concat()
            );
        }
    }
}
