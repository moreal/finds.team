use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use mail::{MailFailure, MailMessage};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::tls::Tls;
use super::{Failure, SmtpConfig, SmtpCredentials, SmtpTls};

const MAX_REPLY_BYTES: u64 = 64 * 1024;
const WRITE_CHUNK_BYTES: usize = 16 * 1024;

pub(super) trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Stream for T {}

impl From<MailFailure> for Failure {
    fn from(failure: MailFailure) -> Self {
        Self::Rejected { failure, retryable: true }
    }
}

async fn bounded<T>(limit: Duration, operation: impl Future<Output = io::Result<T>>) -> Result<T, MailFailure> {
    match timeout(limit, operation).await {
        Ok(result) => result.map_err(|_| MailFailure::Network),
        Err(_) => Err(MailFailure::Timeout),
    }
}

const NO_USABLE_CODE: u16 = 0;

struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn expect(&self, code: u16) -> Result<(), Failure> {
        if self.code == code { Ok(()) } else { Err(Failure::refused(self.code).unwrap_or(Failure::UNSUPPORTED)) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Capabilities {
    starttls: bool,
    auth: bool,
    login: bool,
    plain: bool,
}

impl Capabilities {
    fn parse(lines: &[String]) -> Self {
        let mut capabilities = Self::default();
        for line in lines.iter().skip(1) {
            let line = line.get(4..).unwrap_or_default().to_ascii_uppercase();
            // Some servers advertise "AUTH=LOGIN".
            let mut words = line.split([' ', '=']);
            match words.next() {
                Some("STARTTLS") => capabilities.starttls = true,
                Some("AUTH") => {
                    capabilities.auth = true;
                    for mechanism in words {
                        capabilities.login |= mechanism == "LOGIN";
                        capabilities.plain |= mechanism == "PLAIN";
                    }
                }
                _ => {}
            }
        }
        capabilities
    }
}

pub(super) struct Session {
    stream: BufReader<Box<dyn Stream>>,
    io_timeout: Duration,
    client_name: String,
    capabilities: Capabilities,
}

impl Session {
    pub(super) async fn open(config: &SmtpConfig, tls: Option<&Tls>) -> Result<Self, Failure> {
        let io_timeout = config.read_timeout;
        let (tcp, local) = bounded(config.connect_timeout, async {
            let tcp = TcpStream::connect((config.host.as_str(), config.port)).await?;
            tcp.set_nodelay(true)?;
            let local = tcp.local_addr()?;
            Ok((tcp, local))
        })
        .await?;
        let mut stream: Box<dyn Stream> = Box::new(tcp);
        if let (SmtpTls::Implicit, Some(tls)) = (config.tls, tls) {
            stream = bounded(io_timeout, tls.wrap(stream)).await?;
        }
        let mut session = Self {
            stream: BufReader::new(stream),
            io_timeout,
            client_name: client_name(local),
            capabilities: Capabilities::default(),
        };
        session.read_reply().await?.expect(220)?;
        if !session.extended_hello().await? {
            session.command(&format!("HELO {}", session.client_name)).await?.expect(250)?;
        }
        if let (SmtpTls::Starttls, Some(tls)) = (config.tls, tls) {
            if !session.capabilities.starttls {
                return Err(Failure::UNSUPPORTED);
            }
            session.command("STARTTLS").await?.expect(220)?;
            // Dropping the buffer discards plaintext injected before the handshake.
            let secured = bounded(io_timeout, tls.wrap(session.stream.into_inner())).await?;
            session.stream = BufReader::new(secured);
            session.extended_hello().await?;
        }
        if let Some(credentials) = config.credentials.as_ref().filter(|_| session.capabilities.auth)
            && session.authenticate(credentials).await != Ok(true)
        {
            return Err(Failure::Rejected { failure: MailFailure::Authentication, retryable: false });
        }
        Ok(session)
    }

    pub(super) async fn transmit(&mut self, message: &MailMessage, content: &[u8]) -> Result<(), Failure> {
        self.command(&format!("MAIL FROM:<{}>", message.from.address())).await?.expect(250)?;
        let mut refusals = Vec::new();
        for recipient in message.recipients.all() {
            match self.command(&format!("RCPT TO:<{}>", recipient.address())).await?.code {
                200..=299 => {}
                code @ 400..=599 => refusals.push(code),
                _ => return Err(Failure::Rejected { failure: MailFailure::InvalidRecipient, retryable: true }),
            }
        }
        if !refusals.is_empty() {
            let retryable = refusals.iter().all(|code| *code < 500);
            return Err(Failure::Rejected { failure: MailFailure::InvalidRecipient, retryable });
        }
        self.submit(content).await
    }

    async fn submit(&mut self, content: &[u8]) -> Result<(), Failure> {
        let unproven = |code| Failure::refused(code).unwrap_or(Failure::Indeterminate(MailFailure::Unknown));
        let ready = self.command("DATA").await.map_err(Failure::Indeterminate)?;
        if ready.code != 354 {
            return Err(unproven(ready.code));
        }
        self.write(&dot_stuffed_and_terminated(content)).await.map_err(Failure::Indeterminate)?;
        let receipt = self.read_reply().await.map_err(Failure::Indeterminate)?;
        if receipt.code == 250 { Ok(()) } else { Err(unproven(receipt.code)) }
    }

    pub(super) async fn quit(mut self) {
        if self.write(b"QUIT\r\n").await.is_ok() {
            let _ = bounded(self.io_timeout, self.stream.shutdown()).await;
        }
    }

    async fn extended_hello(&mut self) -> Result<bool, MailFailure> {
        let reply = self.command(&format!("EHLO {}", self.client_name)).await?;
        let supported = reply.code == 250;
        if supported {
            self.capabilities = Capabilities::parse(&reply.lines);
        }
        Ok(supported)
    }

    async fn authenticate(&mut self, credentials: &SmtpCredentials) -> Result<bool, MailFailure> {
        let SmtpCredentials { username, password } = credentials;
        let code = if self.capabilities.login {
            let mut code = self.command("AUTH LOGIN").await?.code;
            for answer in [username, password] {
                if code == 334 {
                    code = self.command(&STANDARD.encode(answer)).await?.code;
                }
            }
            code
        } else if self.capabilities.plain {
            let response = STANDARD.encode(format!("{username}\0{username}\0{password}"));
            self.command(&format!("AUTH PLAIN {response}")).await?.code
        } else {
            return Ok(false);
        };
        Ok(code == 235)
    }

    async fn command(&mut self, line: &str) -> Result<Reply, MailFailure> {
        self.write(format!("{line}\r\n").as_bytes()).await?;
        self.read_reply().await
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), MailFailure> {
        for chunk in bytes.chunks(WRITE_CHUNK_BYTES) {
            bounded(self.io_timeout, async {
                self.stream.write_all(chunk).await?;
                self.stream.flush().await
            })
            .await?;
        }
        Ok(())
    }

    async fn read_reply(&mut self) -> Result<Reply, MailFailure> {
        let mut input = (&mut self.stream).take(MAX_REPLY_BYTES);
        let mut lines: Vec<String> = Vec::new();
        loop {
            let mut line = Vec::new();
            bounded(self.io_timeout, input.read_until(b'\n', &mut line)).await?;
            if !line.ends_with(b"\n") {
                return Ok(Reply { code: NO_USABLE_CODE, lines });
            }
            lines.push(String::from_utf8_lossy(&line).trim_end().to_owned());
            if line.get(3) != Some(&b'-') {
                let code = lines[0].get(..3).and_then(|code| code.parse().ok()).unwrap_or(NO_USABLE_CODE);
                return Ok(Reply { code, lines });
            }
        }
    }
}

fn client_name(local: SocketAddr) -> String {
    let valid =
        |name: &String| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
    hostname::get().ok().and_then(|name| name.into_string().ok()).filter(valid).unwrap_or_else(|| match local.ip() {
        IpAddr::V4(ip) => format!("[{ip}]"),
        IpAddr::V6(ip) => format!("[IPv6:{ip}]"),
    })
}

fn dot_stuffed_and_terminated(content: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(content.len() + 64);
    for line in content.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b".") {
            output.push(b'.');
        }
        output.extend(line);
    }
    if !output.ends_with(b"\r\n") {
        output.extend(b"\r\n");
    }
    output.extend(b".\r\n");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_dot_stuffed_and_terminated_on_its_own_line() {
        assert_eq!(dot_stuffed_and_terminated(b".a\r\nb.\r\n..\r\n"), b"..a\r\nb.\r\n...\r\n.\r\n");
        assert_eq!(dot_stuffed_and_terminated(b"a"), b"a\r\n.\r\n");
    }

    #[test]
    fn capabilities_are_case_insensitive_and_skip_the_greeting() {
        let parse = |lines: &[&str]| Capabilities::parse(&lines.iter().map(|line| (*line).into()).collect::<Vec<_>>());
        assert_eq!(parse(&["250-STARTTLS", "250 OK"]), Capabilities::default());
        assert_eq!(
            parse(&["250-host", "250-starttls", "250-Auth CRAM-MD5 plain", "250"]),
            Capabilities { starttls: true, auth: true, login: false, plain: true }
        );
        assert_eq!(
            parse(&["250-host", "250 AUTH=LOGIN"]),
            Capabilities { auth: true, login: true, ..Default::default() }
        );
    }
}
