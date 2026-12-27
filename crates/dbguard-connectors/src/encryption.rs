//! Encryption settings that check the server's certificate.

use std::sync::Arc;

use dbguard_core::{Error, Result, model::Target};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};

/// Checks everything except the name. Used only when the user's own file is the
/// one thing that is trusted, as Google advises for Cloud SQL.
#[derive(Debug)]
struct AnyName(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for AnyName {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let checked = self
            .0
            .verify_server_cert(certificate, others, name, ocsp, now);
        match checked {
            // The name is looked at last, after the signature and the dates.
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0
            .verify_tls12_signature(message, certificate, signature)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0
            .verify_tls13_signature(message, certificate, signature)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn bad(e: impl std::fmt::Display) -> Error {
    Error::Blocked(format!("The certificate file cannot be used: {e}"))
}

fn read_certificates(file: &str) -> Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(file)
        .map_err(bad)?
        .map(|c| c.map_err(bad))
        .collect()
}

pub fn tls_config(target: &Target) -> Result<ClientConfig> {
    let mut roots = RootCertStore::empty();
    if !target.ca_only {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    if !target.ca_file.is_empty() {
        for certificate in read_certificates(&target.ca_file)? {
            roots.add(certificate).map_err(bad)?;
        }
    }
    if roots.is_empty() {
        return Err(bad("it holds no certificate that can be trusted"));
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(bad)?;
    let builder = if target.ca_only {
        let check = WebPkiServerVerifier::builder_with_provider(roots.into(), provider)
            .build()
            .map_err(bad)?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyName(check)))
    } else {
        builder.with_root_certificates(roots)
    };
    if target.client_cert.is_empty() {
        return Ok(builder.with_no_client_auth());
    }
    let key = PrivateKeyDer::from_pem_file(&target.client_key)
        .map_err(|e| Error::Blocked(format!("The client key cannot be used: {e}")))?;
    builder
        .with_client_auth_cert(read_certificates(&target.client_cert)?, key)
        .map_err(bad)
}
