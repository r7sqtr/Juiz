use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

use juiz_core::{ConnectionConfiguration, DatabaseError, ErrorKind, TlsMode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::pem::PemObject;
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

/// The certificate authorities in the configuration's CA file, or none when it names no file. A file that cannot be
/// read or holds no usable certificate is an error, so a mistake in its path does not go unnoticed.
pub(crate) async fn extra_roots(configuration: &ConnectionConfiguration) -> Result<Vec<CertificateDer<'static>>, DatabaseError> {
    let Some(file) = configuration.tls_ca_file.as_deref().filter(|file| !file.is_empty()) else {
        return Ok(Vec::new());
    };
    let failure = |message: String| DatabaseError::new(ErrorKind::ConnectionFailed, message);
    let contents = tokio::fs::read(expand_home(file))
        .await
        .map_err(|error| failure(format!("Could not read the CA certificate file {file}: {error}")))?;
    let roots = CertificateDer::pem_slice_iter(&contents)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| failure(format!("The CA certificate file {file} is not valid: {error}")))?;
    if roots.is_empty() {
        return Err(failure(format!("The CA certificate file {file} contains no PEM certificate.")));
    }
    let mut store = RootCertStore::empty();
    for root in &roots {
        store.add(root.clone()).map_err(|error| failure(format!("The CA certificate file {file} is not valid: {error}")))?;
    }
    Ok(roots)
}

/// `file` with a leading `~/` replaced by the user's home directory.
fn expand_home(file: &str) -> PathBuf {
    file.strip_prefix("~/")
        .and_then(|rest| std::env::home_dir().map(|home| home.join(rest)))
        .unwrap_or_else(|| PathBuf::from(file))
}

/// A connector that encrypts without checking the certificate (`Required`) or verifies it against the system
/// trust store, the configuration's CA file and the server name (`VerifyFull`).
pub(crate) async fn connector(configuration: &ConnectionConfiguration) -> Result<TlsConnector, DatabaseError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| tls_error(&error))?;
    let config = match configuration.tls_mode {
        TlsMode::Disabled => return Err(DatabaseError::new(ErrorKind::ConnectionFailed, "TLS is disabled for this connection.")),
        TlsMode::Required => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate { algorithms: provider.signature_verification_algorithms }))
            .with_no_client_auth(),
        TlsMode::VerifyFull => {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(native_roots().iter().cloned());
            roots.add_parsable_certificates(extra_roots(configuration).await?);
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

    #[tokio::test]
    async fn builds_connectors_for_both_tls_modes() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::PostgreSql, "db.example.com", "u");
        configuration.tls_mode = TlsMode::Required;
        assert!(connector(&configuration).await.is_ok());
        configuration.tls_mode = TlsMode::VerifyFull;
        assert!(connector(&configuration).await.is_ok());
        configuration.tls_mode = TlsMode::Disabled;
        assert!(connector(&configuration).await.is_err());
    }

    #[tokio::test]
    async fn trusts_servers_signed_by_the_ca_file() {
        let file = CaFile::new("trusted", TEST_CA);
        let roots = extra_roots(&file.configuration()).await.unwrap();
        assert_eq!(roots.len(), 1);

        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(roots);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider).build().unwrap();
        let server = CertificateDer::from_pem_slice(SERVER_SIGNED_BY_TEST_CA.as_bytes()).unwrap();
        let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(2_000_000_000));
        let verify = |name: &str| verifier.verify_server_cert(&server, &[], &ServerName::try_from(name).unwrap(), &[], now);

        assert!(verify("db.example.com").is_ok());
        assert!(verify("10.0.0.5").is_ok());
        assert!(verify("127.0.0.1").is_err());
        assert!(verify("other.example.com").is_err());
        assert!(connector(&file.configuration()).await.is_ok());
    }

    #[tokio::test]
    async fn refuses_ca_files_without_a_usable_certificate() {
        let message = |error: DatabaseError| error.message;
        let empty = CaFile::new("empty", "no certificate here\n");
        assert!(message(extra_roots(&empty.configuration()).await.unwrap_err()).contains("contains no PEM certificate"));
        assert!(connector(&empty.configuration()).await.is_err());

        let garbage = CaFile::new("garbage", "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n");
        assert!(message(extra_roots(&garbage.configuration()).await.unwrap_err()).contains("is not valid"));

        let mut missing = empty.configuration();
        missing.tls_ca_file = Some("/nonexistent/juiz-ca.crt".into());
        assert!(message(extra_roots(&missing).await.unwrap_err()).contains("Could not read the CA certificate file"));
    }

    #[test]
    fn expands_the_home_directory_in_the_ca_file_path() {
        assert_eq!(expand_home("/etc/ca.crt"), PathBuf::from("/etc/ca.crt"));
        assert_eq!(expand_home("~/ca.crt"), std::env::home_dir().unwrap().join("ca.crt"));
    }

    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBHzCBxgIJAPVc7z+SvUYkMAoGCCqGSM49BAMCMBcxFTATBgNVBAMMDEp1aXog
dGVzdCBDQTAgFw0yNjEyMTcwODIyNDRaGA8yMTI2MTEyMzA4MjI0NFowFzEVMBMG
A1UEAwwMSnVpeiB0ZXN0IENBMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEM1+t
6Bau01ne8oBQEACmsFh3K8rMQDJFmIzbBEyPrb3zLRiJga5NLKA2BwAOY9tebtQp
DtkVOWBPRWM5lR/stzAKBggqhkjOPQQDAgNIADBFAiB/mpp5JJuJX9pjgkCWg3Yu
xe3Vw8hfBRCIq8RDHN42fQIhALVSg0AFxVExJjjMtcT4mj6JFhp2EzAY2nwBZGZr
hJnd
-----END CERTIFICATE-----
";

    const SERVER_SIGNED_BY_TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBVTCB/aADAgECAgkA8nmWIMJ2x+QwCgYIKoZIzj0EAwIwFzEVMBMGA1UEAwwM
SnVpeiB0ZXN0IENBMCAXDTI2MTIxNzA4MjI0NFoYDzIxMjYxMTIzMDgyMjQ0WjAZ
MRcwFQYDVQQDDA5kYi5leGFtcGxlLmNvbTBZMBMGByqGSM49AgEGCCqGSM49AwEH
A0IABD0v25ekbcsC0huTxP/8J7XE3Q/cHk0QM7OlIm3iQjNaSC1N09xBDF4wxlOM
nTIlVuvS4bJx0cPrGOHtsHNZKkCjLjAsMB8GA1UdEQQYMBaCDmRiLmV4YW1wbGUu
Y29thwQKAAAFMAkGA1UdEwQCMAAwCgYIKoZIzj0EAwIDRwAwRAIgSxPRp7OVbbhc
4g2A7qRMF1b2EupgebogFgE5Lnfjw0kCIFIcKisoyuVFXuTuPcxrIbpTeQbsVqsa
NEPkeaCo69Mn
-----END CERTIFICATE-----
";

    /// A CA file in the temporary directory, removed when dropped.
    struct CaFile {
        path: PathBuf,
    }

    impl CaFile {
        fn new(name: &str, contents: &str) -> Self {
            let path = std::env::temp_dir().join(format!("juiz-ca-{}-{name}.crt", std::process::id()));
            std::fs::write(&path, contents).unwrap();
            Self { path }
        }

        fn configuration(&self) -> ConnectionConfiguration {
            let mut configuration = ConnectionConfiguration::new(DatabaseKind::PostgreSql, "db.example.com", "u");
            configuration.tls_mode = TlsMode::VerifyFull;
            configuration.tls_ca_file = Some(self.path.to_string_lossy().into_owned());
            configuration
        }
    }

    impl Drop for CaFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
