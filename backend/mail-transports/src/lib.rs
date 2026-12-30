//! SMTP and Amazon SES implementations of [`mail::MailTransport`].

mod ses;
mod smtp;

pub use aws_sdk_sesv2::Client as SesClient;
pub use ses::{SesTransport, ses_client};
pub use smtp::{SmtpConfig, SmtpCredentials, SmtpTls, SmtpTransport};

fn require(condition: bool, message: &'static str) -> Result<(), mail::InvalidMail> {
    if condition { Ok(()) } else { Err(mail::InvalidMail(message)) }
}
