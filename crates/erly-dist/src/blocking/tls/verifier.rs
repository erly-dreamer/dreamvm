//! rustls verifier shims that wrap caller-supplied verifier traits.
//!
//! Two shims:
//! - [`CatchUnwindServerVerifier`]: client-side, wraps [`ServerCertVerifier`]
//!   under `catch_unwind` and delegates to rustls's built-in WebPki verifier
//!   for chain validation first.
//! - [`CatchUnwindClientVerifier`]: server-side, delegates chain validation to
//!   a rustls `WebPkiClientVerifier` first, then calls the caller's
//!   [`ConsumerClientVerifier`] hook under `catch_unwind`.
//!
//! Both convert caught panics into a rendered [`VerifyError`] wrapped as
//! `rustls::Error::Other`, which the adapter then translates to
//! [`TlsDistBlockingError::TlsCertVerification`].
//!
//! Also exports [`NoOpServerVerifier`] and [`NoOpClientVerifier`] for use
//! with `TlsClientMode::Insecure` and `TlsServerMode::Insecure`.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, OtherError, SignatureScheme};

use crate::blocking::tls::config::{
    ClientCertVerifier as ConsumerClientVerifier, ServerCertVerifier as ConsumerServerVerifier,
};
use crate::blocking::tls::error::VerifyError;
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convert a panic payload to a human-readable string.
fn payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Wrap a [`VerifyError`] as `rustls::Error::Other` so the typed error survives
/// the `rustls::Error` -> `io::Error` wrapping that `complete_io` performs.
///
/// `Error::Other(OtherError(Arc<dyn Error + ...>))` preserves the concrete type
/// through `io::Error::new(InvalidData, rustls_error)`. The handshake drivers
/// walk the source chain to recover the `VerifyError` and surface it as
/// `TlsDistBlockingError::TlsCertVerification` rather than the generic
/// `TlsHandshakeIo` variant.
fn verify_err_to_rustls(err: VerifyError) -> Error {
    Error::Other(OtherError(std::sync::Arc::new(err)))
}

/// Call the server hook under `catch_unwind`.
///
/// The hook receives the certificate slices the verifier was handed; the
/// borrow is asserted unwind-safe because the closure only reads data
/// owned by the caller's frame (no aliasing mutation, no drop on unwind).
///
/// A returned [`VerifyError`] and a caught panic both surface as
/// `Err(rustls::Error::Other)` wrapping the typed error (see
/// [`verify_err_to_rustls`]); the panic's payload is rendered into the
/// error's message.
fn call_server_hook_catching_panic(
    hook: &Arc<dyn ConsumerServerVerifier>,
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    node: &NodeName,
) -> Result<(), Error> {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        hook.verify(end_entity, intermediates, node)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(verify_err_to_rustls(e)),
        Err(payload) => {
            let msg = payload_to_string(payload.as_ref());
            // A panic payload is an arbitrary `Any`, not a typed `Error`, so
            // there is no typed source to preserve here -- render it.
            Err(verify_err_to_rustls(VerifyError::new(format!(
                "verifier panicked: {msg}"
            ))))
        }
    }
}

/// Call the client hook under `catch_unwind`, with the same contract as
/// [`call_server_hook_catching_panic`].
fn call_client_hook_catching_panic(
    hook: &Arc<dyn ConsumerClientVerifier>,
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
) -> Result<(), Error> {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        hook.verify(end_entity, intermediates, None)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(verify_err_to_rustls(e)),
        Err(payload) => {
            let msg = payload_to_string(payload.as_ref());
            // A panic payload is an arbitrary `Any`, not a typed `Error`, so
            // there is no typed source to preserve here -- render it.
            Err(verify_err_to_rustls(VerifyError::new(format!(
                "verifier panicked: {msg}"
            ))))
        }
    }
}

/// Verify a TLS 1.2 signature using the ring default provider.
fn ring_verify_tls12(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let algos = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    rustls::crypto::verify_tls12_signature(message, cert, dss, &algos)
}

/// Verify a TLS 1.3 signature using the ring default provider.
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

/// rustls [`ServerCertVerifier`] shim that:
/// 1. Delegates chain validation to the inner WebPki verifier.
/// 2. If `require_ocsp_staple` is set, rejects servers that do not staple an
///    OCSP response (enforced via the `ocsp_response` slice passed to
///    `verify_server_cert` by rustls 0.23).
/// 3. Calls the caller's [`ConsumerServerVerifier`] hook under `catch_unwind`
///    (only when `extra` is `Some`).
pub(crate) struct CatchUnwindServerVerifier {
    pub(crate) inner: Arc<rustls::client::WebPkiServerVerifier>,
    pub(crate) extra: Option<Arc<dyn ConsumerServerVerifier>>,
    pub(crate) peer_node: NodeName,
    /// When `true`, reject a server that sends an empty OCSP response.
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
        // rustls 0.23 passes the server's stapled CertificateStatus bytes
        // (empty slice when not stapled) as `ocsp_response` here.
        // Rejection returns `rustls::Error::General`, which the handshake
        // driver surfaces as `TlsDistBlockingError::TlsHandshakeIo`.
        if self.require_ocsp_staple && ocsp_response.is_empty() {
            return Err(Error::General(
                "server did not staple an OCSP response (require_ocsp_staple = true)".to_owned(),
            ));
        }

        // Step 3: caller hook under catch_unwind (when provided).
        if let Some(extra) = &self.extra {
            call_server_hook_catching_panic(extra, end_entity, intermediates, &self.peer_node)?;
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

/// rustls [`ClientCertVerifier`] shim that:
/// 1. Delegates chain validation to the inner WebPki verifier.
/// 2. Calls the caller's [`ConsumerClientVerifier`] hook under `catch_unwind`.
///
/// Mirrors [`CatchUnwindServerVerifier`]'s two-step structure so the
/// caller hook runs after X.509 chain validation passes on both the
/// client and server sides.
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
        // Step 1: standard X.509 chain validation.
        self.chain
            .verify_client_cert(end_entity, intermediates, now)?;

        // Step 2: caller hook under catch_unwind.
        call_client_hook_catching_panic(&self.extra, end_entity, intermediates)?;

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
// NoOpServerVerifier -- TlsMode::Insecure client side
// ---------------------------------------------------------------------------

/// A server cert verifier that accepts everything.
///
/// **Test fixtures only.** Never use in production.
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
// NoOpClientVerifier -- TlsMode::Insecure server side
// ---------------------------------------------------------------------------

/// A client cert verifier that accepts everything (including absent certs).
///
/// **Test fixtures only.** Never use in production.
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
