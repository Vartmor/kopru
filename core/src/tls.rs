//! TLS ayarları ve sertifika teşhisi.
//!
//! Doğrulama iki aşamalı: önce gömülü Mozilla kök sertifikaları (her
//! platformda aynı davranır, IP adresli DoH sunucularını da doğrular);
//! olmazsa işletim sisteminin sertifika deposu. İkincisi, HTTPS taraması
//! yapan antivirüslerin (kendi kök sertifikalarını Windows'a ekledikleri için)
//! araya girdiği bilgisayarlarda gerekir; tarayıcılar da böyle davranır.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, OtherError, RootCertStore,
    SignatureScheme,
};
use tokio::net::TcpStream;
use tokio::time::timeout;

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
struct Hybrid {
    webpki: Arc<WebPkiServerVerifier>,
    platform: Option<rustls_platform_verifier::Verifier>,
}

impl ServerCertVerifier for Hybrid {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let result =
            self.webpki
                .verify_server_cert(end_entity, intermediates, server_name, ocsp, now);
        let result = match (result, &self.platform) {
            (Err(Error::InvalidCertificate(CertificateError::UnknownIssuer)), Some(platform)) => {
                platform.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            }
            (result, _) => result,
        };
        result.map_err(|error| {
            Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
                CertificateRejection {
                    error,
                    issuer: describe_issuer(end_entity),
                },
            ))))
        })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

#[derive(Debug)]
struct CertificateRejection {
    error: Error,
    issuer: Option<String>,
}

impl std::fmt::Display for CertificateRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for CertificateRejection {}

pub(crate) fn certificate_error(error: &anyhow::Error) -> Option<String> {
    let rejection = error.chain().find_map(|mut cause| {
        // Hyper and Tokio wrap TLS errors in nested I/O errors.
        while let Some(io) = cause.downcast_ref::<std::io::Error>() {
            cause = io.get_ref()?;
        }
        let tls = cause.downcast_ref::<Error>()?;
        let Error::InvalidCertificate(CertificateError::Other(OtherError(reason))) = tls else {
            return None;
        };
        reason.downcast_ref::<CertificateRejection>()
    })?;
    let detail = match rejection.error {
        Error::InvalidCertificate(CertificateError::UnknownIssuer) => "sertifika tanınmıyor",
        _ => "sertifika reddedildi",
    };
    Some(match &rejection.issuer {
        Some(issuer) => format!("{detail} (veren: {issuer})"),
        None => detail.into(),
    })
}

/// Köprünün kendi HTTPS istekleri (DoH, test, indirme) için TLS ayarı.
pub fn client_config() -> ClientConfig {
    let provider = provider();
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .expect("kök sertifikalar");
    let platform = rustls_platform_verifier::Verifier::new(provider.clone()).ok();
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS sürümleri")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Hybrid { webpki, platform }))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg
}

/// Yalnızca teşhis için: sertifikayı kabul eder ama hiçbir veri gönderilmez.
#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Bir sunucunun (ör. 1.1.1.1:443) gönderdiği sertifikayı kimin imzaladığını
/// döndürür. Araya giren antivirüs ya da ağ cihazını tanımak için.
pub async fn peer_issuer(addr: SocketAddr) -> Result<String> {
    let p = provider();
    let cfg = ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(p)))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
    let tcp = timeout(Duration::from_secs(5), TcpStream::connect(addr)).await??;
    let name = ServerName::IpAddress(addr.ip().into());
    let tls = timeout(Duration::from_secs(5), connector.connect(name, tcp)).await??;
    let cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .context("sertifika yok")?;
    describe_issuer(cert).context("sertifikayı veren okunamadı")
}

fn describe_issuer(der: &[u8]) -> Option<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(der).ok()?;
    let issuer: String = cert
        .issuer()
        .to_string()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(200)
        .collect();
    (!issuer.is_empty()).then_some(issuer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issuer_survives_nested_io_errors() {
        let rejection = CertificateRejection {
            error: Error::InvalidCertificate(CertificateError::UnknownIssuer),
            issuer: Some("CN=Köprü Test".into()),
        };
        let tls =
            Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(rejection))));
        let transport =
            std::io::Error::other(std::io::Error::new(std::io::ErrorKind::InvalidData, tls));
        assert_eq!(
            certificate_error(&transport.into()).as_deref(),
            Some("sertifika tanınmıyor (veren: CN=Köprü Test)")
        );
    }

    #[test]
    fn malformed_certificate_has_no_issuer() {
        assert_eq!(describe_issuer(b"not a certificate"), None);
    }
}
