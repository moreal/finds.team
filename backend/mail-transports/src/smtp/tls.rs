use std::sync::Arc;

use mail::InvalidMail;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use super::session::Stream;
use crate::require;

pub(super) struct Tls {
    connector: TlsConnector,
    server_name: ServerName<'static>,
}

impl Tls {
    pub(super) fn new(host: &str, extra_roots: &[Vec<u8>]) -> Result<Self, InvalidMail> {
        let server_name = ServerName::try_from(host.to_owned()).map_err(|_| InvalidMail("Invalid SMTP host"))?;
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        for root in extra_roots {
            roots.add(CertificateDer::from_slice(root)).map_err(|_| InvalidMail("Invalid SMTP root certificate"))?;
        }
        require(!roots.is_empty(), "No trusted root certificates are available for SMTP")?;
        let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("AWS-LC supports the default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self { connector: TlsConnector::from(Arc::new(config)), server_name })
    }

    pub(super) async fn wrap(&self, stream: Box<dyn Stream>) -> std::io::Result<Box<dyn Stream>> {
        Ok(Box::new(self.connector.connect(self.server_name.clone(), stream).await?))
    }
}
