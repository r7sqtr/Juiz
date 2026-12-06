use std::net::IpAddr;
use std::sync::{Arc, Once, OnceLock};

use juiz_core::{ConnectionConfiguration, DatabaseError, ErrorKind, TlsMode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio_rustls::TlsConnector;

/// Makes ring the process-wide rustls provider unless one is installed, for libraries that build their own
/// TLS configuration from the process default.
pub(crate) fn install_default_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The certificates the operating system trusts, loaded once per process.
pub(crate) fn native_roots() -> &'static [CertificateDer<'static>] {
    static ROOTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    ROOTS.get_or_init(|| rustls_native_certs::load_native_certs().certs)
}

/// A connector that encrypts without checking the certificate (`Required`) or verifies it against the system
/// trust store and the server name (`VerifyFull`).
pub(crate) fn connector(mode: TlsMode) -> Result<TlsConnector, DatabaseError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| tls_error(&error))?;
    let config = match mode {
        TlsMode::Disabled => return Err(DatabaseError::new(ErrorKind::ConnectionFailed, "TLS is disabled for this connection.")),
        TlsMode::Required => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate { algorithms: provider.signature_verification_algorithms }))
            .with_no_client_auth(),
        TlsMode::VerifyFull => {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(native_roots().iter().cloned());
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    Ok(TlsConnector::from(Arc::new(config)))
}

/// The name to verify the certificate against: the TLS host name, or the IP address when that is all there is.
pub(crate) fn server_name(configuration: &ConnectionConfiguration) -> Result<ServerName<'static>, DatabaseError> {
    if let Some(name) = configuration.tls_host_name() {
        return ServerName::try_from(name.to_owned())
            .map_err(|_| DatabaseError::new(ErrorKind::ConnectionFailed, format!("{name} is not a valid TLS host name.")));
    }
    let address = configuration.tls_server_name.as_deref().unwrap_or(&configuration.host);
    address
        .parse::<IpAddr>()
        .map(|ip| ServerName::IpAddress(ip.into()))
        .map_err(|_| DatabaseError::new(ErrorKind::ConnectionFailed, format!("{address} is not a valid TLS host name.")))
}

pub(crate) fn tls_error(error: &dyn std::fmt::Display) -> DatabaseError {
    DatabaseError::new(ErrorKind::ConnectionFailed, format!("TLS failed: {error}"))
}

/// Accepts any certificate but still checks that the handshake was signed by its key.
#[derive(Debug)]
struct AcceptAnyCertificate {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use juiz_core::DatabaseKind;

    #[test]
    fn verifies_tunnelled_connections_against_the_given_name() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::PostgreSql, "127.0.0.1", "u");
        assert!(matches!(server_name(&configuration).unwrap(), ServerName::IpAddress(_)));
        configuration.tls_server_name = Some("db.example.com".into());
        assert_eq!(server_name(&configuration).unwrap(), ServerName::try_from("db.example.com").unwrap());
    }

    #[test]
    fn builds_connectors_for_both_tls_modes() {
        assert!(connector(TlsMode::Required).is_ok());
        assert!(connector(TlsMode::VerifyFull).is_ok());
        assert!(connector(TlsMode::Disabled).is_err());
    }
}
