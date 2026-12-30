use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use finds_application::Error as ApplicationError;
use finds_domain::career::SiteUrl;
use finds_domain::uri::SiteHost;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, LOCATION};
use rustls::{ClientConfig, RootCertStore};

use crate::SourceConfig;
use crate::web::WebFailure;

pub struct Response {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

#[async_trait]
pub trait Network: Send + Sync {
    async fn resolve(&self, host: &SiteHost) -> Result<Vec<IpAddr>, String>;

    /// Sends one GET without following redirects, connecting to nothing but `addresses`.
    async fn get(
        &self,
        url: &SiteUrl,
        accept: &'static str,
        addresses: PublicAddresses,
    ) -> Result<Response, WebFailure>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicAddresses(Vec<SocketAddr>);

impl PublicAddresses {
    pub fn check(host: &SiteHost, addresses: Vec<IpAddr>) -> Result<Self, WebFailure> {
        if addresses.is_empty() {
            return Err(WebFailure::NoAddress(host.clone()));
        }
        if !addresses.iter().copied().all(is_public) {
            return Err(WebFailure::NonPublicAddress(host.clone()));
        }
        Ok(Self(addresses.into_iter().map(|address| SocketAddr::new(address, 0)).collect()))
    }

    #[cfg(test)]
    pub fn loopback(port: u16) -> Self {
        Self(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))])
    }
}

impl Resolve for PublicAddresses {
    fn resolve(&self, _: Name) -> Resolving {
        let addresses: Addrs = Box::new(self.0.clone().into_iter());
        Box::pin(std::future::ready(Ok(addresses)))
    }
}

fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => match address.to_ipv4_mapped() {
            Some(mapped) => is_public_v4(mapped),
            None => {
                !(address.is_unspecified()
                    || address.is_loopback()
                    || address.is_multicast()
                    || address.is_unique_local()
                    || address.is_unicast_link_local()
                    || matches!(address.segments(), [0x2001, 0xdb8, ..]))
            }
        },
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    !matches!(
        address.octets(),
        [0 | 10 | 127 | 224.., ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 168, ..]
            | [198, 18..=19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

pub fn trusted_roots() -> Result<RootCertStore, ApplicationError> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err(ApplicationError::Infrastructure("No trusted root certificates were found".into()));
    }
    Ok(roots)
}

pub struct Internet {
    config: SourceConfig,
    tls: ClientConfig,
}

impl Internet {
    pub fn new(config: &SourceConfig, roots: RootCertStore) -> Result<Self, ApplicationError> {
        let tls = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| ApplicationError::Infrastructure("TLS is not available".into()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self { config: config.clone(), tls })
    }

    /// Each client can only ever connect to `addresses`, so it must not outlive the request they
    /// were checked for.
    fn client(&self, addresses: PublicAddresses) -> reqwest::Result<reqwest::Client> {
        reqwest::Client::builder()
            .tls_backend_preconfigured(self.tls.clone())
            .dns_resolver(addresses)
            .no_proxy()
            .https_only(true)
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(format!("{} (+{})", self.config.user_agent_product, self.config.contact_url.as_str()))
            .connect_timeout(self.config.connect_timeout)
            .timeout(self.config.request_timeout)
            .build()
    }

    async fn read(
        &self,
        url: &SiteUrl,
        accept: &'static str,
        addresses: PublicAddresses,
    ) -> reqwest::Result<Result<Response, WebFailure>> {
        let mut response = self.client(addresses)?.get(url.as_str()).header(ACCEPT, accept).send().await?;
        let status = response.status().as_u16();
        if !(100..=599).contains(&status) {
            return Ok(Err(WebFailure::transport("HTTP status must be between 100 and 599")));
        }
        let location =
            response.headers().get(LOCATION).map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > self.config.maximum_response_bytes {
                return Ok(Err(WebFailure::TooLarge(self.config.maximum_response_bytes)));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Ok(Response { status, location, body }))
    }

    fn failure(&self, url: &SiteUrl, error: reqwest::Error) -> WebFailure {
        let url = url.as_str();
        if error.is_timeout() && error.is_connect() {
            let limit = self.config.connect_timeout.as_millis();
            return WebFailure::Timeout(format!("Connect timeout has expired [url={url}, connect_timeout={limit} ms]"));
        }
        if error.is_timeout() {
            let limit = self.config.request_timeout.as_millis();
            return WebFailure::Timeout(format!("Request timeout has expired [url={url}, request_timeout={limit} ms]"));
        }
        let mut cause: &dyn Error = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        WebFailure::transport(&cause.to_string())
    }
}

#[async_trait]
impl Network for Internet {
    async fn resolve(&self, host: &SiteHost) -> Result<Vec<IpAddr>, String> {
        match tokio::net::lookup_host((host.as_str(), 443)).await {
            Ok(addresses) => Ok(addresses.map(|address| address.ip()).collect()),
            Err(error) => {
                let error = error.to_string();
                Err(format!("{host}: {}", error.trim_start_matches("failed to lookup address information: ")))
            }
        }
    }

    async fn get(
        &self,
        url: &SiteUrl,
        accept: &'static str,
        addresses: PublicAddresses,
    ) -> Result<Response, WebFailure> {
        self.read(url, accept, addresses).await.map_err(|error| self.failure(url, error))?
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::time::Duration;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::testing::{host, url};

    fn checked(addresses: &[&str]) -> Result<PublicAddresses, WebFailure> {
        PublicAddresses::check(&host("jobs.example"), addresses.iter().map(|a| a.parse().unwrap()).collect())
    }

    #[test]
    fn hosts_are_accepted_only_when_every_address_is_public() {
        assert!(checked(&["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946", "::ffff:93.184.216.34"]).is_ok());
        assert_eq!(checked(&[]).unwrap_err(), WebFailure::NoAddress(host("jobs.example")));
        for blocked in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "febf::1",
            "ff02::1",
        ] {
            let rejected = checked(&["93.184.216.34", blocked]);
            assert_eq!(rejected.unwrap_err(), WebFailure::NonPublicAddress(host("jobs.example")), "{blocked}");
        }
        for allowed in ["100.63.0.1", "100.128.0.1", "172.15.0.1", "172.32.0.1", "192.0.1.1", "198.20.0.1", "223.1.1.1"]
        {
            assert!(checked(&[allowed]).is_ok(), "{allowed}");
        }
    }

    struct TlsServer {
        port: u16,
        roots: RootCertStore,
        requests: tokio::sync::mpsc::UnboundedReceiver<String>,
    }

    /// Answers every connection on loopback as `jobs.example` with the response for its path. A
    /// path without a response never gets one.
    async fn serve(responses: Vec<(&'static str, Vec<u8>)>) -> TlsServer {
        let certified = rcgen::generate_simple_self_signed(["jobs.example".to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certified.cert.der().clone()).unwrap();
        let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der()).into();
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, requests) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut stream) = acceptor.accept(stream).await else { continue };
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let path = request.split(' ').nth(1).unwrap().to_owned();
                let _ = sender.send(request);
                match responses.iter().find(|(candidate, _)| *candidate == path) {
                    Some((_, response)) => {
                        let _ = stream.write_all(response).await;
                        let _ = stream.shutdown().await;
                    }
                    None => std::future::pending().await,
                }
            }
        });
        TlsServer { port, roots, requests }
    }

    fn response(head: &str, body: &[u8]) -> Vec<u8> {
        let head = format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n", body.len());
        [head.as_bytes(), body].concat()
    }

    fn limited(bytes: usize) -> SourceConfig {
        SourceConfig {
            maximum_response_bytes: bytes,
            request_timeout: Duration::from_millis(500),
            ..SourceConfig::default()
        }
    }

    #[tokio::test]
    async fn requests_identify_the_crawler_and_bound_the_decompressed_body() {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&[b'a'; 1000]).unwrap();
        let gzip = gzip.finish().unwrap();
        assert!(gzip.len() < 100);
        let mut server = serve(vec![
            ("/start", response("302 Found\r\nLocation: /next", b"redirect")),
            ("/exact", response("200 OK", &[b'a'; 100])),
            ("/large", response("200 OK", &[b'a'; 101])),
            ("/gzip", response("200 OK\r\nContent-Encoding: gzip", &gzip)),
            ("/odd", response("999 Odd", b"")),
        ])
        .await;
        let internet = Internet::new(&limited(100), server.roots.clone()).unwrap();
        let get = |path: &str| {
            let target = url(&format!("https://jobs.example{path}"));
            let internet = &internet;
            let addresses = PublicAddresses::loopback(server.port);
            async move { internet.get(&target, "text/html", addresses).await }
        };

        let redirect = get("/start").await.unwrap();
        assert_eq!((redirect.status, redirect.location.as_deref()), (302, Some("/next")));
        assert_eq!(get("/exact").await.unwrap().body.len(), 100);
        assert_eq!(get("/large").await.err(), Some(WebFailure::TooLarge(100)));
        assert_eq!(get("/gzip").await.err(), Some(WebFailure::TooLarge(100)));
        let odd = get("/odd").await.err().unwrap();
        assert_eq!(odd.to_string(), "HTTP status must be between 100 and 599");

        let request = server.requests.recv().await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /start http/1.1\r\n"));
        for header in [
            "host: jobs.example",
            "accept: text/html",
            "accept-encoding: gzip,deflate",
            "user-agent: finds.team (+https://finds.team/contact)",
        ] {
            assert!(request.contains(&format!("\r\n{header}\r\n")), "{header} missing in {request}");
        }
        assert!(!request.contains("cookie"));
    }

    #[tokio::test]
    async fn slow_untrusted_and_refused_servers_are_typed_failures() {
        let server = serve(vec![("/", response("200 OK", b"ok"))]).await;
        let trusting = Internet::new(&limited(100), server.roots.clone()).unwrap();
        let slow = trusting
            .get(&url("https://jobs.example/slow?q=1"), "text/html", PublicAddresses::loopback(server.port))
            .await
            .err();
        assert_eq!(
            slow,
            Some(WebFailure::Timeout(
                "Request timeout has expired [url=https://jobs.example/slow?q=1, request_timeout=500 ms]".into()
            ))
        );

        let server = serve(vec![("/", response("200 OK", b"ok"))]).await;
        let distrusting = Internet::new(&limited(100), RootCertStore::empty()).unwrap();
        let addresses = PublicAddresses::loopback(server.port);
        let untrusted = distrusting.get(&url("https://jobs.example/"), "text/html", addresses).await.err();
        assert!(matches!(&untrusted, Some(WebFailure::Transport(reason)) if reason.contains("certificate")));

        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap().local_addr().unwrap().port();
        let refused =
            trusting.get(&url("https://jobs.example/"), "text/html", PublicAddresses::loopback(closed)).await.err();
        assert!(matches!(&refused, Some(WebFailure::Transport(reason)) if reason.contains("refused")), "{refused:?}");
    }
}
