use std::error::Error;

use lettre::address::Envelope;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::{Address, Message};
use mail::MailMessage;

pub(super) fn render(message: &MailMessage, message_id: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let recipients = message.recipients.all().map(|mailbox| mailbox.address().parse()).collect::<Result<_, _>>()?;
    let mut builder = Message::builder()
        .envelope(Envelope::new(Some(message.from.address().parse::<Address>()?), recipients)?)
        .date_now()
        .message_id(Some(message_id.to_owned()))
        .from(mailbox(&message.from)?)
        .subject(message.subject());
    if let Some(reply_to) = &message.reply_to {
        builder = builder.reply_to(mailbox(reply_to)?);
    }
    for to in message.recipients.to() {
        builder = builder.to(mailbox(to)?);
    }
    for cc in message.recipients.cc() {
        builder = builder.cc(mailbox(cc)?);
    }
    let text = message.content.text().map(|text| SinglePart::plain(text.to_owned()));
    let html = message.content.html().map(|html| SinglePart::html(html.to_owned()));
    let rendered = match (text, html) {
        (Some(text), Some(html)) => builder.multipart(MultiPart::alternative().singlepart(text).singlepart(html))?,
        (Some(part), None) | (None, Some(part)) => builder.singlepart(part)?,
        (None, None) => return Err("Mail content is missing".into()),
    };
    Ok(rendered.formatted())
}

fn mailbox(mailbox: &mail::Mailbox) -> Result<Mailbox, Box<dyn Error>> {
    Ok(Mailbox::new(mailbox.name().map(str::to_owned), mailbox.address().parse()?))
}
