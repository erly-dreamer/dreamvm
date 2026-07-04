//! TLS `{verify_fun, {F, InitState}}` -- per-certificate path-validation
//! callback applied on the VM.
//!
//! # What OTP's `verify_fun` is
//!
//! `ssl:connect`/`ssl:listen` accept `{verify_fun, {Fun, InitialUserState}}`.
//! During X.509 path validation OTP applies
//!
//! ```erlang
//! Fun(OtpCert :: #'OTPCertificate'{}, Event, UserState) ->
//!     {valid, UserState} | {valid_peer, UserState}
//!   | {fail, Reason} | {unknown, UserState}.
//! ```
//!
//! once per certificate in the presented path, where
//!
//! ```erlang
//! Event = valid | valid_peer
//!       | {bad_cert, Reason :: atom() | {revoked, atom()}}
//!       | {extension, #'Extension'{}}
//! ```
//!
//! - `valid` fires for each CA certificate the path validator accepts.
//! - `valid_peer` fires for the peer (end-entity) certificate on success.
//! - `{bad_cert, Reason}` fires when path validation rejects a certificate;
//!   the fun may OVERRIDE the failure by returning `{valid, _}`.
//! - `{extension, Ext}` fires for an extension unknown to the ssl app.
//!
//! Returns: `{valid,_}`/`{valid_peer,_}` continue path validation (threading
//! the new `UserState`); `{fail, Reason}` stops immediately, sends an alert, and
//! terminates the handshake; `{unknown,_}` continues (only meaningful on the
//! `{bad_cert,_}`/`{extension,_}` arm).
//!
//! Source: `lib/ssl/src/ssl.erl` (`verify_fun` option docs) and
//! `lib/ssl/src/ssl_handshake.erl` (`validation_fun_and_state` / `apply_user_fun`
//! / `apply_fun`), against the `mise`-pinned OTP 29.
//!
//! # Why a wrapping verifier + a blocking seam
//!
//! rustls' `ServerCertVerifier::verify_server_cert` /
//! `ClientCertVerifier::verify_client_cert` are SYNCHRONOUS and are the only
//! seam that sees the presented certificate chain. Unlike `sni_fun` (whose
//! `LazyConfigAcceptor` route parks on a normal `.await` before the chain
//! exists), the chain is available ONLY inside the sync verifier callback -- so
//! the verify_fun apply must happen there, and OTP's abort-DURING-handshake
//! semantics require returning the rejection synchronously.
//!
//! The callback runs on the trap's tokio worker (NOT the scheduler thread), so
//! we `block_in_place` the worker on the native-callback handle's one-shot while
//! the scheduler (a separate thread) runs the fun on the VM and fulfils it. No
//! scheduler thread blocks; this only ties up the one handshake worker for the
//! duration of the apply, and `block_in_place` frees the runtime to keep other
//! tasks moving. This requires a multi-thread runtime (the daemon); the caller
//! gates on it (`current_thread` drives the trap inline on the scheduler thread,
//! where blocking would deadlock -- there it keeps the honest option error, the
//! `sni_fun` precedent).
//!
//! See `docs/design/native-callback-into-beam.md`.

use std::sync::Arc;

use dreamvm_etf::dream_to_etf_unindexed;
use dreamvm_node_substrate::NativeCallbackHandle;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// One certificate's path-validation event, as OTP fires it.
///
/// `{extension, _}` is intentionally absent: rustls' verifier callback does not
/// surface unknown-extension events (it either accepts the chain or fails it),
/// so DREAM cannot fire it. See the residual note in the crate scope doc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VerifyEvent {
    /// A CA certificate the path validator accepted.
    Valid,
    /// The peer (end-entity) certificate, path-validated OK.
    ValidPeer,
    /// Path validation rejected this certificate; `Reason` is the OTP
    /// `{bad_cert, Reason}` atom. The fun may override by returning `{valid,_}`.
    BadCert(&'static str),
}

impl VerifyEvent {
    /// The `Event` term OTP passes as the fun's second argument.
    fn to_etf(&self) -> EtfTerm {
        match self {
            Self::Valid => EtfTerm::Atom(atom("valid")),
            Self::ValidPeer => EtfTerm::Atom(atom("valid_peer")),
            Self::BadCert(reason) => EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("bad_cert")),
                EtfTerm::Atom(atom(reason)),
            ]),
        }
    }

    /// Whether this is the `{bad_cert,_}`/error arm -- the arm on which OTP's
    /// `apply_user_fun` accepts an `{unknown, _}` return as "continue".
    fn is_error_arm(&self) -> bool {
        matches!(self, Self::BadCert(_))
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("verify_fun event atom fits")
}

/// Why the verify_fun path rejected the handshake. All arms abort; the variant
/// records the cause for logging/observability.
#[derive(Debug)]
pub(crate) enum VerifyFunReject {
    /// The fun returned `{fail, Reason}`.
    Fail(EtfTerm),
    /// `catch Fun(...)` raised -- the handle delivered `{'EXIT', Reason}`.
    Crashed,
    /// The fun returned a term outside the documented result set.
    BadReturn(EtfTerm),
    /// The `#'OTPCertificate'{}` argument could not be decoded from the DER.
    Decode(String),
    /// The native-callback transport failed (scheduler gone / channel closed).
    Transport(String),
}

impl VerifyFunReject {
    /// Map a rejection onto the rustls certificate error that aborts the
    /// handshake. All verify_fun rejections use
    /// `CertificateError::ApplicationVerificationFailure` -- the honest "the
    /// application's verifier rejected this certificate" variant -- except a
    /// decode failure, which is a `BadEncoding`.
    ///
    /// FIDELITY NOTE: the resulting TLS alert atom is rustls' mapping
    /// (`ApplicationVerificationFailure -> access_denied`,
    /// `BadEncoding -> bad_certificate`), NOT necessarily OTP's per-`Reason`
    /// alert (`{fail, {bad_cert, _}} -> bad_certificate`,
    /// `{fail, Other} -> handshake_failure`). The load-bearing behaviour -- the
    /// handshake ABORTS on `{fail,_}` -- is faithful; the alert-description atom
    /// the peer sees is DREAM's, as with the `sni_fun` / `StaplingVerifier`
    /// fidelity notes.
    pub(crate) fn to_rustls_error(&self) -> rustls::Error {
        match self {
            Self::Decode(_) => {
                rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
            }
            _ => rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ),
        }
    }
}

impl std::fmt::Display for VerifyFunReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fail(reason) => write!(f, "verify_fun returned {{fail, {reason:?}}}"),
            Self::Crashed => write!(f, "verify_fun raised ({{'EXIT', _}})"),
            Self::BadReturn(term) => write!(f, "verify_fun returned an undocumented term {term:?}"),
            Self::Decode(msg) => write!(f, "OtpCert decode failed: {msg}"),
            Self::Transport(msg) => write!(f, "verify_fun native-callback failed: {msg}"),
        }
    }
}

/// Whether the user's `verify_fun` is the 3-arity or 4-arity form.
///
/// OTP supports BOTH `fun(OtpCert, Event, UserState)` and
/// `fun(OtpCert, DerCert, Event, UserState)`; `ssl_handshake:apply_fun/5`
/// dispatches on `is_function(Fun, 4)` before `is_function(Fun, 3)`, passing the
/// raw DER as the second argument to the 4-arity form. OTP source:
/// `lib/ssl/src/ssl_handshake.erl` (`apply_fun/5`) and the option validation in
/// `lib/ssl/src/ssl_config.erl` (`opt_verify_fun/3`, which accepts a fun of
/// arity 3 or 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerifyFunArity {
    /// `fun(OtpCert, Event, UserState)`.
    Three,
    /// `fun(OtpCert, DerCert, Event, UserState)` -- gets the raw DER as arg 2.
    Four,
}

/// The seam over "apply the verify_fun on the VM and give me its result".
///
/// The real impl ([`HandleInvoker`]) blocks the verifier worker on the
/// native-callback handle's one-shot; tests inject a recording double so the
/// OTP-contract logic ([`VerifyFunDriver`]) is exercised without a live
/// scheduler.
pub(crate) trait VerifyFunInvoker: Send + Sync + std::fmt::Debug {
    /// Apply the fun over `args` (`[OtpCert, Event, UserState]` for the 3-arity
    /// form, `[OtpCert, DerCert, Event, UserState]` for the 4-arity form),
    /// returning the raw `catch` outcome (the fun's value on a normal return, or
    /// `{'EXIT', Reason}` on a raise).
    fn apply(&self, args: Vec<EtfTerm>) -> Result<EtfTerm, String>;
}

/// The real invoker: blocks the (tokio worker) verifier thread on the handle's
/// one-shot while the scheduler runs the fun on the VM.
#[derive(Clone)]
pub(crate) struct HandleInvoker {
    handle: NativeCallbackHandle,
    fun: EtfTerm,
}

impl HandleInvoker {
    pub(crate) fn new(handle: NativeCallbackHandle, fun: EtfTerm) -> Self {
        Self { handle, fun }
    }
}

impl std::fmt::Debug for HandleInvoker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandleInvoker").finish_non_exhaustive()
    }
}

impl VerifyFunInvoker for HandleInvoker {
    fn apply(&self, args: Vec<EtfTerm>) -> Result<EtfTerm, String> {
        let rx = self
            .handle
            .request_fun(self.fun.clone(), args)
            .map_err(|e| e.to_string())?;
        // Block THIS worker on the one-shot; the scheduler (a separate thread)
        // runs the transient applier and fulfils it. `block_in_place` is valid
        // only on a multi-thread runtime -- the caller gates the whole
        // verify_fun path on that (see the module doc), so we never reach here
        // on a `current_thread` drive.
        tokio::task::block_in_place(|| rx.blocking_recv())
            .map_err(|_| "verify_fun result channel closed before a value".to_string())
    }
}

/// Drives OTP's `verify_fun` contract over a presented certificate chain.
#[derive(Debug)]
pub(crate) struct VerifyFunDriver {
    invoker: Arc<dyn VerifyFunInvoker>,
    init_state: EtfTerm,
    arity: VerifyFunArity,
}

impl VerifyFunDriver {
    pub(crate) fn new(
        invoker: Arc<dyn VerifyFunInvoker>,
        init_state: EtfTerm,
        arity: VerifyFunArity,
    ) -> Self {
        Self {
            invoker,
            init_state,
            arity,
        }
    }

    /// Drive the fun over the chain and return the accept/reject verdict.
    ///
    /// - `peer_der` is the end-entity certificate.
    /// - `intermediate_ders` are rustls' presented intermediates, in rustls
    ///   order (issuer-of-peer first ... root-most last).
    /// - `inner_verdict` is the wrapped verifier's overall decision: `Ok(())`
    ///   on a valid chain, `Err(reason)` on a rejected one, carrying the mapped
    ///   OTP `{bad_cert, Reason}` atom.
    ///
    /// On a valid chain OTP fires `valid` for each CA (starting from the trust
    /// anchor, i.e. root-most first) then `valid_peer` for the peer. On a
    /// rejected chain OTP fires `{bad_cert, Reason}`; DREAM attributes it to the
    /// peer certificate (see the attribution residual in the scope doc). Any
    /// `{fail,_}` aborts; a `{valid,_}` on the `{bad_cert,_}` arm overrides the
    /// rejection and accepts.
    pub(crate) fn run(
        &self,
        peer_der: &[u8],
        intermediate_ders: &[&[u8]],
        inner_verdict: Result<(), &'static str>,
    ) -> Result<(), VerifyFunReject> {
        let mut state = self.init_state.clone();
        match inner_verdict {
            Ok(()) => {
                // Trust anchor first: rustls' last intermediate is closest to
                // the root, so walk intermediates in reverse for OTP order.
                for ca in intermediate_ders.iter().rev() {
                    state = self.event(ca, VerifyEvent::Valid, state)?;
                }
                self.event(peer_der, VerifyEvent::ValidPeer, state)?;
                Ok(())
            }
            Err(reason) => {
                self.event(peer_der, VerifyEvent::BadCert(reason), state)?;
                Ok(())
            }
        }
    }

    /// Apply the fun for one certificate/event, returning the threaded
    /// `UserState` to carry into the next call (or a rejection).
    ///
    /// The argument vector matches the fun's arity: the 4-arity form receives
    /// the raw DER as its second argument (OTP's `DerCert`), exactly as
    /// `ssl_handshake:apply_fun/5` passes it.
    fn event(
        &self,
        der: &[u8],
        event: VerifyEvent,
        state: EtfTerm,
    ) -> Result<EtfTerm, VerifyFunReject> {
        let otp_cert = otp_cert_etf(der).map_err(VerifyFunReject::Decode)?;
        let args = match self.arity {
            VerifyFunArity::Three => vec![otp_cert, event.to_etf(), state],
            VerifyFunArity::Four => {
                vec![
                    otp_cert,
                    EtfTerm::Binary(der.to_vec()),
                    event.to_etf(),
                    state,
                ]
            }
        };
        let outcome = self
            .invoker
            .apply(args)
            .map_err(VerifyFunReject::Transport)?;
        interpret_outcome(outcome, &event)
    }
}

/// Interpret the fun's `catch` outcome against OTP's `apply_user_fun` arms.
fn interpret_outcome(outcome: EtfTerm, event: &VerifyEvent) -> Result<EtfTerm, VerifyFunReject> {
    if let EtfTerm::Tuple(t) = &outcome
        && t.len() == 2
        && let EtfTerm::Atom(a) = &t[0]
    {
        match a.as_str() {
            // {valid, S} | {valid_peer, S}: continue (on the valid arm) or
            // OVERRIDE (on the bad_cert arm) -- thread the new state.
            "valid" | "valid_peer" => return Ok(t[1].clone()),
            // {unknown, S}: OTP accepts this only on the {bad_cert,_}/extension
            // arm; on the valid/valid_peer arm it is a case_clause -> abort.
            "unknown" if event.is_error_arm() => return Ok(t[1].clone()),
            // {fail, Reason}: stop, alert, terminate.
            "fail" => return Err(VerifyFunReject::Fail(t[1].clone())),
            // {'EXIT', Reason}: `catch Fun(...)` raised -> OTP handshake_failure.
            "EXIT" => return Err(VerifyFunReject::Crashed),
            _ => {}
        }
    }
    Err(VerifyFunReject::BadReturn(outcome))
}

/// Decode a DER certificate into the deep `#'OTPCertificate'{}` ETF term OTP
/// passes the fun as its `OtpCert` argument.
///
/// Reuses `dreamvm-bif-crypto`'s deep cert decoder (the same one backing
/// `public_key:pkix_decode_cert(_, otp)` -- deep SPKI + deep standard
/// extensions), then converts the VM term to the `Send`-safe ETF currency the
/// native-callback handle carries. Safe on the verifier's tokio worker: term
/// construction here is heap-independent, exactly as the handle's own
/// `etf_to_dream` arg conversion is.
fn otp_cert_etf(der: &[u8]) -> Result<EtfTerm, String> {
    let term = dreamvm_bif_crypto::decode_otp_certificate_deep(der)
        .map_err(|_| "OTPCertificate decode failed".to_string())?;
    dream_to_etf_unindexed(&term).map_err(|e| format!("OTPCertificate ETF encode failed: {e}"))
}

/// Map a rustls certificate-verification error onto the OTP `{bad_cert, Reason}`
/// atom the fun sees.
///
/// Covers the common path-validation failures; an unmapped error defaults to
/// `unknown_ca` (the dominant self-signed / missing-anchor case under
/// `verify_peer`). The exact `Reason` is not load-bearing for the abort
/// decision -- the fun sees a `{bad_cert, _}` either way -- but the mapped
/// atoms match OTP's `ssl_handshake:path_validation_alert/3` naming.
pub(crate) fn bad_cert_reason(err: &rustls::Error) -> &'static str {
    use rustls::CertificateError;
    match err {
        rustls::Error::InvalidCertificate(CertificateError::Expired)
        | rustls::Error::InvalidCertificate(CertificateError::NotValidYet) => "cert_expired",
        rustls::Error::InvalidCertificate(CertificateError::Revoked) => "cert_revoked",
        rustls::Error::InvalidCertificate(CertificateError::NotValidForName)
        | rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext { .. }) => {
            "hostname_check_failed"
        }
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => "unknown_ca",
        _ => "unknown_ca",
    }
}

/// End-to-end proof seam: build a `{verify_fun, F}` driver over `handle` + the
/// live closure `fun` (ETF, e.g. from `NativeCallbackHandle::apply`) with
/// `init_state`, and run it over a presented chain -- returning `Ok(())` on
/// accept or `Err(display)` on reject.
///
/// This is EXACTLY the logic `VerifyFunServerVerifier` /
/// `VerifyFunClientVerifier` run inside the (synchronous) rustls verifier
/// callback. It is exposed (hidden from docs) so an end-to-end test can drive
/// the on-VM apply -- the blocking native-callback seam -- against a REAL
/// `Scheduler` running a REAL `.beam` verify_fun, without standing up a full TLS
/// socket (the socket path is proven by the `sni_fun` end-to-end test, which
/// shares the same native-callback machinery).
///
/// MUST be called from a multi-thread tokio worker: it `block_in_place`s on the
/// native-callback one-shot while the scheduler (a separate thread) runs the fun
/// and fulfils it.
#[doc(hidden)]
pub fn drive_verify_fun_over_chain(
    handle: &NativeCallbackHandle,
    fun: EtfTerm,
    init_state: EtfTerm,
    arity_is_four: bool,
    peer_der: &[u8],
    intermediate_ders: &[&[u8]],
    chain_valid: Result<(), &'static str>,
) -> Result<(), String> {
    let arity = if arity_is_four {
        VerifyFunArity::Four
    } else {
        VerifyFunArity::Three
    };
    let invoker = Arc::new(HandleInvoker::new(handle.clone(), fun));
    let driver = VerifyFunDriver::new(invoker, init_state, arity);
    driver
        .run(peer_der, intermediate_ders, chain_valid)
        .map_err(|rej| rej.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A recording verify_fun double: captures each `(event, user_state)` the
    /// driver applies and returns programmed outcomes in order. Lets the
    /// OTP-contract logic be exercised without a live scheduler -- the real
    /// on-VM apply is proven separately (the `sni_fun` native-callback path).
    #[derive(Debug)]
    struct RecordingInvoker {
        /// Programmed outcomes, one per expected call, consumed front-to-back.
        outcomes: Mutex<std::collections::VecDeque<EtfTerm>>,
        /// Captured full argument vector per call, in order.
        calls: Mutex<Vec<Vec<EtfTerm>>>,
    }

    impl RecordingInvoker {
        fn new(outcomes: Vec<EtfTerm>) -> Arc<Self> {
            Arc::new(Self {
                outcomes: Mutex::new(outcomes.into_iter().collect()),
                calls: Mutex::new(Vec::new()),
            })
        }
        /// The captured `(event, user_state)` per call -- the last two args,
        /// regardless of arity (the event is always second-to-last).
        fn calls(&self) -> Vec<(EtfTerm, EtfTerm)> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|args| {
                    let n = args.len();
                    (args[n - 2].clone(), args[n - 1].clone())
                })
                .collect()
        }
        /// The raw argument vectors, in call order.
        fn arg_vecs(&self) -> Vec<Vec<EtfTerm>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl VerifyFunInvoker for RecordingInvoker {
        fn apply(&self, args: Vec<EtfTerm>) -> Result<EtfTerm, String> {
            self.calls.lock().unwrap().push(args);
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| "RecordingInvoker: unexpected extra call".to_string())
        }
    }

    fn atom_t(s: &str) -> EtfTerm {
        EtfTerm::Atom(atom(s))
    }
    fn ok_valid(state: &str) -> EtfTerm {
        EtfTerm::Tuple(vec![atom_t("valid"), atom_t(state)])
    }

    /// A real DER cert (rcgen self-signed) so the `OtpCert` decode path runs for
    /// real -- the driver decodes each presented DER into `#'OTPCertificate'{}`.
    fn real_cert_der(san: &str) -> Vec<u8> {
        let ck = rcgen::generate_simple_self_signed(vec![san.to_string()])
            .expect("rcgen self-signed cert");
        ck.cert.der().to_vec()
    }

    /// A valid single-cert (no intermediates) chain fires exactly `valid_peer`
    /// for the peer, threading the initial user state.
    #[test]
    fn valid_leaf_only_fires_valid_peer() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![ok_valid("s1")]);
        let driver = VerifyFunDriver::new(inv.clone(), atom_t("init"), VerifyFunArity::Three);

        driver
            .run(&peer, &[], Ok(()))
            .expect("valid_peer accepted must succeed");

        let calls = inv.calls();
        assert_eq!(calls.len(), 1, "one call for a leaf-only chain");
        assert_eq!(calls[0].0, atom_t("valid_peer"), "peer event is valid_peer");
        assert_eq!(calls[0].1, atom_t("init"), "initial user state threaded in");
    }

    /// The 3-arity form passes exactly `[OtpCert, Event, UserState]`, and the
    /// `OtpCert` is the DEEP `pkix_decode_cert(_, otp)` shape -- an
    /// `'OTPCertificate'` whose SPKI is `'OTPSubjectPublicKeyInfo'` (the nested
    /// field OTP deep-decodes). Proves the deep-shape residual is closed.
    #[test]
    fn three_arity_passes_deep_otp_cert() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![ok_valid("s1")]);
        let driver = VerifyFunDriver::new(inv.clone(), atom_t("init"), VerifyFunArity::Three);
        driver.run(&peer, &[], Ok(())).expect("accept");

        let args = inv.arg_vecs();
        assert_eq!(args[0].len(), 3, "3-arity: [OtpCert, Event, UserState]");
        assert_otp_certificate_deep(&args[0][0]);
    }

    /// The 4-arity form passes `[OtpCert, DerCert, Event, UserState]`: the raw
    /// presented DER is the SECOND argument (OTP's `DerCert`), the event and
    /// state slide to args 3/4, and the `OtpCert` is still the deep shape.
    #[test]
    fn four_arity_passes_der_as_second_arg() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![ok_valid("s1")]);
        let driver = VerifyFunDriver::new(inv.clone(), atom_t("init"), VerifyFunArity::Four);
        driver.run(&peer, &[], Ok(())).expect("accept");

        let args = inv.arg_vecs();
        assert_eq!(
            args[0].len(),
            4,
            "4-arity: [OtpCert, DerCert, Event, UserState]"
        );
        // Arg 2 is the raw DER, byte-for-byte the presented certificate.
        assert_eq!(
            args[0][1],
            EtfTerm::Binary(peer.clone()),
            "DerCert (arg 2) is the raw presented DER"
        );
        assert_otp_certificate_deep(&args[0][0]);
        // Event and state occupy args 3 and 4.
        assert_eq!(args[0][2], atom_t("valid_peer"), "event is arg 3");
        assert_eq!(args[0][3], atom_t("init"), "user state is arg 4");
    }

    /// Assert an `OtpCert` ETF term is the deep `pkix_decode_cert(_, otp)` shape:
    /// tag `'OTPCertificate'`, and the tbs SPKI (index 7) is the deep
    /// `'OTPSubjectPublicKeyInfo'` record (not the bare `'SubjectPublicKeyInfo'`).
    fn assert_otp_certificate_deep(otp_cert: &EtfTerm) {
        let EtfTerm::Tuple(cert) = otp_cert else {
            panic!("OtpCert is a tuple");
        };
        assert!(
            matches!(&cert[0], EtfTerm::Atom(a) if a.as_str() == "OTPCertificate"),
            "tag is 'OTPCertificate'"
        );
        let EtfTerm::Tuple(tbs) = &cert[1] else {
            panic!("OTPTBSCertificate is a tuple");
        };
        let EtfTerm::Tuple(spki) = &tbs[7] else {
            panic!("SPKI is a tuple");
        };
        assert!(
            matches!(&spki[0], EtfTerm::Atom(a) if a.as_str() == "OTPSubjectPublicKeyInfo"),
            "SPKI is the DEEP 'OTPSubjectPublicKeyInfo' (not bare 'SubjectPublicKeyInfo')"
        );
    }

    /// A valid chain with an intermediate fires `valid` for the CA (trust-anchor
    /// order: root-most first) then `valid_peer` for the peer, threading the
    /// user state returned by each call into the next.
    #[test]
    fn valid_chain_fires_valid_then_valid_peer_threading_state() {
        let peer = real_cert_der("leaf.test");
        let ca = real_cert_der("ca.test");
        // ca is the sole intermediate (issuer-of-peer == root-most).
        let inv = RecordingInvoker::new(vec![ok_valid("after_ca"), ok_valid("after_peer")]);
        let driver = VerifyFunDriver::new(inv.clone(), atom_t("init"), VerifyFunArity::Three);

        driver
            .run(&peer, &[ca.as_slice()], Ok(()))
            .expect("valid chain accepted");

        let calls = inv.calls();
        assert_eq!(calls.len(), 2, "one call per presented cert");
        assert_eq!(calls[0].0, atom_t("valid"), "CA event is valid");
        assert_eq!(calls[0].1, atom_t("init"), "CA sees initial state");
        assert_eq!(calls[1].0, atom_t("valid_peer"), "peer event is valid_peer");
        assert_eq!(
            calls[1].1,
            atom_t("after_ca"),
            "peer sees the state the CA call returned (threaded)"
        );
    }

    /// A `{fail, Reason}` return aborts -- the load-bearing rejection path.
    #[test]
    fn fail_return_aborts() {
        let peer = real_cert_der("leaf.test");
        let fail = EtfTerm::Tuple(vec![atom_t("fail"), atom_t("i_refuse")]);
        let inv = RecordingInvoker::new(vec![fail]);
        let driver = VerifyFunDriver::new(inv, atom_t("init"), VerifyFunArity::Three);

        let rej = driver
            .run(&peer, &[], Ok(()))
            .expect_err("a {fail,_} return must abort");
        assert!(matches!(rej, VerifyFunReject::Fail(_)));
        // The abort maps to a rustls cert error (aborts the handshake).
        assert!(matches!(
            rej.to_rustls_error(),
            rustls::Error::InvalidCertificate(_)
        ));
    }

    /// On a rejected chain the fun sees `{bad_cert, Reason}`; a `{valid,_}`
    /// return OVERRIDES the rejection and accepts (OTP's documented override).
    #[test]
    fn bad_cert_valid_override_accepts() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![ok_valid("overridden")]);
        let driver = VerifyFunDriver::new(inv.clone(), atom_t("init"), VerifyFunArity::Three);

        driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect("a {valid,_} on the bad_cert arm overrides -> accept");

        let calls = inv.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0,
            EtfTerm::Tuple(vec![atom_t("bad_cert"), atom_t("unknown_ca")]),
            "the fun sees {{bad_cert, unknown_ca}}"
        );
    }

    /// On a rejected chain a `{fail,_}` confirms the rejection (aborts).
    #[test]
    fn bad_cert_fail_aborts() {
        let peer = real_cert_der("leaf.test");
        let fail = EtfTerm::Tuple(vec![atom_t("fail"), atom_t("nope")]);
        let inv = RecordingInvoker::new(vec![fail]);
        let driver = VerifyFunDriver::new(inv, atom_t("init"), VerifyFunArity::Three);

        let rej = driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect_err("{fail,_} confirms the rejection");
        assert!(matches!(rej, VerifyFunReject::Fail(_)));
    }

    /// `{unknown, S}` continues on the `{bad_cert,_}` arm (accept, thread state).
    #[test]
    fn unknown_on_bad_cert_arm_continues() {
        let peer = real_cert_der("leaf.test");
        let unknown = EtfTerm::Tuple(vec![atom_t("unknown"), atom_t("s")]);
        let inv = RecordingInvoker::new(vec![unknown]);
        let driver = VerifyFunDriver::new(inv, atom_t("init"), VerifyFunArity::Three);

        driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect("{unknown,_} on the bad_cert arm continues");
    }

    /// `{unknown, S}` on the valid/valid_peer arm is NOT a documented return
    /// there (OTP case_clause) -> abort as a bad return.
    #[test]
    fn unknown_on_valid_arm_is_bad_return() {
        let peer = real_cert_der("leaf.test");
        let unknown = EtfTerm::Tuple(vec![atom_t("unknown"), atom_t("s")]);
        let inv = RecordingInvoker::new(vec![unknown]);
        let driver = VerifyFunDriver::new(inv, atom_t("init"), VerifyFunArity::Three);

        let rej = driver
            .run(&peer, &[], Ok(()))
            .expect_err("{unknown,_} on the valid_peer arm is a bad return");
        assert!(matches!(rej, VerifyFunReject::BadReturn(_)));
    }

    /// A crashed fun (`catch` -> `{'EXIT', Reason}`) aborts.
    #[test]
    fn crashed_fun_aborts() {
        let peer = real_cert_der("leaf.test");
        let exit = EtfTerm::Tuple(vec![atom_t("EXIT"), atom_t("badmatch")]);
        let inv = RecordingInvoker::new(vec![exit]);
        let driver = VerifyFunDriver::new(inv, atom_t("init"), VerifyFunArity::Three);

        let rej = driver
            .run(&peer, &[], Ok(()))
            .expect_err("a crashed fun aborts");
        assert!(matches!(rej, VerifyFunReject::Crashed));
    }

    /// The event term shapes match OTP exactly.
    #[test]
    fn event_terms_match_otp_shapes() {
        assert_eq!(VerifyEvent::Valid.to_etf(), atom_t("valid"));
        assert_eq!(VerifyEvent::ValidPeer.to_etf(), atom_t("valid_peer"));
        assert_eq!(
            VerifyEvent::BadCert("unknown_ca").to_etf(),
            EtfTerm::Tuple(vec![atom_t("bad_cert"), atom_t("unknown_ca")])
        );
    }

    /// rustls errors map to OTP-faithful `{bad_cert, Reason}` atoms.
    #[test]
    fn rustls_error_to_bad_cert_reason() {
        use rustls::CertificateError;
        assert_eq!(
            bad_cert_reason(&rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer
            )),
            "unknown_ca"
        );
        assert_eq!(
            bad_cert_reason(&rustls::Error::InvalidCertificate(
                CertificateError::Expired
            )),
            "cert_expired"
        );
        assert_eq!(
            bad_cert_reason(&rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName
            )),
            "hostname_check_failed"
        );
    }
}
