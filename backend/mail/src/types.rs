use std::collections::{BTreeSet, HashSet};
use std::fmt;

use uuid::Uuid;

use crate::{InvalidMail, require};

pub(crate) fn valid_header_value(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MailMessageId(pub Uuid);

impl fmt::Display for MailMessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Mailbox {
    address: String,
    name: Option<String>,
}

impl Mailbox {
    pub fn new(address: impl Into<String>, name: Option<String>) -> Result<Self, InvalidMail> {
        let address = address.into();
        require(valid_address(&address), "Invalid mailbox address")?;
        require(name.as_deref().is_none_or(valid_header_value), "Invalid mailbox display name")?;
        Ok(Self { address, name })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

fn valid_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else { return false };
    let atom = |atom: &str| {
        !atom.is_empty() && atom.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~-".contains(&b))
    };
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    address.len() <= 254
        && local.len() <= 64
        && domain.len() <= 253
        && local.split('.').all(atom)
        && domain.contains('.')
        && domain.split('.').all(label)
}

impl fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mailbox(<redacted>)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipients {
    to: Vec<Mailbox>,
    cc: Vec<Mailbox>,
    bcc: Vec<Mailbox>,
}

impl Recipients {
    pub fn new(to: Vec<Mailbox>, cc: Vec<Mailbox>, bcc: Vec<Mailbox>) -> Result<Self, InvalidMail> {
        let recipients = Self { to, cc, bcc };
        let mut addresses = HashSet::new();
        require(recipients.all().next().is_some(), "At least one recipient is required")?;
        require(
            recipients.all().all(|mailbox| addresses.insert(mailbox.address.to_ascii_lowercase())),
            "Recipient addresses must be unique",
        )?;
        Ok(recipients)
    }

    pub fn to(&self) -> &[Mailbox] {
        &self.to
    }

    pub fn cc(&self) -> &[Mailbox] {
        &self.cc
    }

    pub fn bcc(&self) -> &[Mailbox] {
        &self.bcc
    }

    pub fn all(&self) -> impl Iterator<Item = &Mailbox> {
        self.to.iter().chain(&self.cc).chain(&self.bcc)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MailContent {
    text: Option<String>,
    html: Option<String>,
}

impl MailContent {
    pub fn new(text: Option<String>, html: Option<String>) -> Result<Self, InvalidMail> {
        require(text.is_some() || html.is_some(), "At least one mail content alternative is required")?;
        require(
            [&text, &html].into_iter().flatten().all(|content| !content.trim().is_empty()),
            "Mail content must not be blank",
        )?;
        Ok(Self { text, html })
    }

    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    pub fn html(&self) -> Option<&str> {
        self.html.as_deref()
    }
}

impl fmt::Debug for MailContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MailContent(<redacted>)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MailMessage {
    pub id: MailMessageId,
    pub from: Mailbox,
    pub recipients: Recipients,
    subject: String,
    pub content: MailContent,
    tags: BTreeSet<String>,
    pub reply_to: Option<Mailbox>,
}

impl MailMessage {
    pub fn new(
        id: MailMessageId,
        from: Mailbox,
        recipients: Recipients,
        subject: String,
        content: MailContent,
        tags: impl IntoIterator<Item = String>,
        reply_to: Option<Mailbox>,
    ) -> Result<Self, InvalidMail> {
        let tags: BTreeSet<_> = tags.into_iter().collect();
        require(valid_header_value(&subject), "Invalid mail subject")?;
        require(tags.iter().all(|tag| valid_header_value(tag)), "Invalid mail tag")?;
        Ok(Self { id, from, recipients, subject, content, tags, reply_to })
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn tags(&self) -> &BTreeSet<String> {
        &self.tags
    }
}

impl fmt::Debug for MailMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MailMessage({}, <redacted>)", self.id)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct MailProvider(String);

impl MailProvider {
    pub fn new(value: impl Into<String>) -> Result<Self, InvalidMail> {
        let value = value.into();
        require(valid_header_value(&value), "Invalid mail provider")?;
        Ok(Self(value))
    }

    /// For provider names fixed in source code.
    pub fn from_static(value: &'static str) -> Self {
        Self(value.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MailProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for MailProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(address: &str) -> Mailbox {
        Mailbox::new(address, None).unwrap()
    }

    #[test]
    fn mailboxes_reject_malformed_addresses_and_header_injection() {
        for address in ["a@example.test", "a.b+c@sub.example.test"] {
            assert_eq!(mailbox(address).address(), address);
        }
        let long = format!("{}@example.test", "a".repeat(65));
        for address in [
            "",
            "a",
            "a@b",
            "@example.test",
            "a@@example.test",
            "a b@example.test",
            "a@-x.test",
            "a@x-.test",
            "a@x..test",
            ".a@example.test",
            "a@example.test\r\nBcc: b@example.test",
            "한@example.test",
            &long,
        ] {
            assert!(Mailbox::new(address, None).is_err(), "{address}");
        }
        for name in ["", " ", "a\nb", "a\u{2028}b"] {
            assert!(Mailbox::new("a@example.test", Some(name.into())).is_err());
        }
    }

    #[test]
    fn recipients_and_content_reject_empty_and_duplicate_values() {
        assert!(Recipients::new(vec![], vec![], vec![]).is_err());
        assert!(Recipients::new(vec![mailbox("a@x.test")], vec![], vec![mailbox("A@X.TEST")]).is_err());
        assert!(MailContent::new(None, None).is_err());
        assert!(MailContent::new(Some(" ".into()), Some("html".into())).is_err());
        assert!(MailContent::new(None, Some("html".into())).is_ok());
    }

    #[test]
    fn diagnostics_redact_mail_content() {
        let build = |subject: &str, tag: &str| {
            MailMessage::new(
                MailMessageId(Uuid::nil()),
                mailbox("sender@example.test"),
                Recipients::new(vec![mailbox("private@example.test")], vec![], vec![]).unwrap(),
                subject.into(),
                MailContent::new(Some("secret".into()), None).unwrap(),
                [tag.to_owned()],
                None,
            )
        };
        let message = build("Subject", "TAG").unwrap();
        let shown = format!("{message:?} {:?} {:?}", message.recipients, message.content);
        assert!(!shown.contains("private") && !shown.contains("secret") && !shown.contains("Subject"));
        assert!(build("a\r\nb", "TAG").is_err());
        assert!(build("Subject", "").is_err());
    }
}
