//! rustls verifier shims for `erly-erldist-tls-tokio`.
//!
//! Mirrors `erly-erldist-tls-blocking::verifier` exactly. The same shim
//! types work for both the blocking and tokio adapters; they are duplicated
//! (not shared) because each crate carries its own `VerifyError` and its own
//! consumer verifier traits to keep the dep tree clean.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, OtherError, SignatureScheme};

use crate::config::{
    ClientCertVerifier as ConsumerClientVerifier, ServerCertVerifier as ConsumerServerVerifier,
    VerifyError,
};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn verify_err_to_rustls(err: VerifyError) -> Error {
    Error::Other(OtherError(std::sync::Arc::new(err)))
}

fn call_server_hook_catching_panic(
    hook: &Arc<dyn ConsumerServerVerifier>,
    cert_bytes: Vec<u8>,
    intermediates_bytes: Vec<Vec<u8>>,
    node: NodeName,
) -> Result<(), Error> {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let cert = CertificateDer::from(cert_bytes);
        let ints: Vec<CertificateDer<'_>> = intermediates_bytes
            .iter()
            .map(|b| CertificateDer::from(b.as_slice()))
            .collect();
        hook.verify(&cert, &ints, &node)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(verify_err_to_rustls(e)),
        Err(payload) => {
            let msg = payload_to_string(payload.as_ref());
            // A panic payload is arbitrary `Any`, not a typed `Error`, so
            // there is no typed source to preserve here -- render it.
            Err(verify_err_to_rustls(VerifyError::new(format!(
                "verifier panicked: {msg}"
            ))))
        }
    }
}

fn call_client_hook_catching_panic(
    hook: &Arc<dyn ConsumerClientVerifier>,
    cert_bytes: Vec<u8>,
    intermediates_bytes: Vec<Vec<u8>>,
) -> Result<(), Error> {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let cert = CertificateDer::from(cert_bytes);
        let ints: Vec<CertificateDer<'_>> = intermediates_bytes
            .iter()
            .map(|b| CertificateDer::from(b.as_slice()))
            .collect();
        hook.verify(&cert, &ints, None)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(verify_err_to_rustls(e)),
        Err(payload) => {
            let msg = payload_to_string(payload.as_ref());
            // A panic payload is arbitrary `Any`, not a typed `Error`, so
            // there is no typed source to preserve here -- render it.
            Err(verify_err_to_rustls(VerifyError::new(format!(
                "verifier panicked: {msg}"
            ))))
        }
    }
}

fn ring_verify_tls12(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let algos = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    rustls::crypto::verify_tls12_signature(message, cert, dss, &algos)
}

fn ring_verify_tls13(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let algos = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    rustls::crypto::verify_tls13_signature(message, cert, dss, &algos)
}

fn ring_supported_schemes() -> Vec<SignatureScheme> {
    rustls::crypto::ring::default_provider()
        .signature_verification_algorithms
        .supported_schemes()
        .to_vec()
}

// ---------------------------------------------------------------------------
// CatchUnwindServerVerifier
// ---------------------------------------------------------------------------

/// rustls `ServerCertVerifier` shim: chain validation first, then optional
/// consumer hook under catch_unwind, then optional OCSP staple check.
pub(crate) struct CatchUnwindServerVerifier {
    pub(crate) inner: Arc<rustls::client::WebPkiServerVerifier>,
    pub(crate) extra: Option<Arc<dyn ConsumerServerVerifier>>,
    pub(crate) peer_node: NodeName,
    pub(crate) require_ocsp_staple: bool,
}

impl fmt::Debug for CatchUnwindServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatchUnwindServerVerifier")
            .field("peer_node", &self.peer_node)
            .finish_non_exhaustive()
    }
}

impl ServerCertVerifier for CatchUnwindServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // Step 1: standard X.509 chain validation.
        self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;

        // Step 2: OCSP staple requirement check.
        if self.require_ocsp_staple && ocsp_response.is_empty() {
            return Err(Error::General(
                "server did not staple an OCSP response (require_ocsp_staple = true)".to_owned(),
            ));
        }

        // Step 3: consumer hook under catch_unwind (when provided).
        if let Some(extra) = &self.extra {
            let cert_bytes = end_entity.to_vec();
            let intermediates_bytes: Vec<Vec<u8>> =
                intermediates.iter().map(|c| c.to_vec()).collect();

            call_server_hook_catching_panic(
                extra,
                cert_bytes,
                intermediates_bytes,
                self.peer_node.clone(),
            )?;
        }

        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

// ---------------------------------------------------------------------------
// CatchUnwindClientVerifier
// ---------------------------------------------------------------------------

/// rustls `ClientCertVerifier` shim: chain validation first, then consumer
/// hook under catch_unwind.
pub(crate) struct CatchUnwindClientVerifier {
    pub(crate) chain: Arc<dyn ClientCertVerifier>,
    pub(crate) extra: Arc<dyn ConsumerClientVerifier>,
}

impl fmt::Debug for CatchUnwindClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatchUnwindClientVerifier")
            .finish_non_exhaustive()
    }
}

impl ClientCertVerifier for CatchUnwindClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.chain.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.chain
            .verify_client_cert(end_entity, intermediates, now)?;

        let cert_bytes = end_entity.to_vec();
        let intermediates_bytes: Vec<Vec<u8>> = intermediates.iter().map(|c| c.to_vec()).collect();

        call_client_hook_catching_panic(&self.extra, cert_bytes, intermediates_bytes)?;

        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chain.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chain.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chain.supported_verify_schemes()
    }
}

// ---------------------------------------------------------------------------
// NoOpServerVerifier -- TlsClientMode::Insecure
// ---------------------------------------------------------------------------

/// A server cert verifier that accepts everything. **Test fixtures only.**
#[derive(Debug)]
pub(crate) struct NoOpServerVerifier;

impl ServerCertVerifier for NoOpServerVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ring_verify_tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ring_verify_tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ring_supported_schemes()
    }
}

// ---------------------------------------------------------------------------
// NoOpClientVerifier -- TlsServerMode::Insecure
// ---------------------------------------------------------------------------

/// A client cert verifier that accepts everything. **Test fixtures only.**
#[derive(Debug)]
pub(crate) struct NoOpClientVerifier;

impl ClientCertVerifier for NoOpClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn offer_client_auth(&self) -> bool {
        false
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ring_verify_tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ring_verify_tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ring_supported_schemes()
    }
}

// ---------------------------------------------------------------------------
// try_extract_verify_error -- recover typed VerifyError from io::Error
// ---------------------------------------------------------------------------

/// Attempt to recover a typed [`VerifyError`] from an `io::Error` produced by
/// tokio-rustls's I/O during TLS handshake.
///
/// tokio-rustls wraps `rustls::Error` as `io::Error::new(InvalidData, rustls_error)`.
/// When the inner rustls error is `Error::Other(OtherError(arc))` and the arc
/// is a `VerifyError`, this function recovers it so we can surface
/// `TlsDistTokioError::TlsCertVerification` with the original typed reason.
pub(crate) fn try_extract_verify_error(
    e: &std::io::Error,
) -> Option<crate::error::TlsDistTokioError> {
    use rustls::{Error as RustlsError, OtherError};

    let rustls_err = e.get_ref()?.downcast_ref::<RustlsError>()?;

    if let RustlsError::Other(OtherError(arc)) = rustls_err
        && let Some(ve) = arc.downcast_ref::<VerifyError>()
    {
        return Some(crate::error::TlsDistTokioError::TlsCertVerification(
            ve.clone(),
        ));
    }
    None
}
