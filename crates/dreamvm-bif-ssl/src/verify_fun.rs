//! TLS `{verify_fun, {F, InitState}}`: per-certificate path-validation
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
//! Source: OTP `ssl:verify_fun` option docs and `ssl_handshake`
//! (`validation_fun_and_state` / `apply_user_fun` / `apply_fun`), against the
//! `mise`-pinned OTP 29.
//!
//! # Why a wrapping verifier and a blocking seam
//!
//! rustls's `ServerCertVerifier::verify_server_cert` and
//! `ClientCertVerifier::verify_client_cert` are synchronous and are the only
//! seam that sees the presented certificate chain. Unlike `sni_fun` (whose
//! `LazyConfigAcceptor` route parks on a normal `.await` before the chain
//! exists), the chain is available only inside the sync verifier callback, so
//! the verify_fun apply must happen there, and OTP's abort-during-handshake
//! semantics require returning the rejection synchronously.
//!
//! The callback runs on the trap's tokio worker (not the scheduler thread), so
//! the verifier `block_in_place`s the worker on the native-callback handle's
//! one-shot while the scheduler (a separate thread) runs the fun on the VM and
//! fulfils it. No scheduler thread blocks; this ties up the one handshake worker
//! for the duration of the apply, and `block_in_place` frees the runtime to keep
//! other tasks moving. This requires a multi-thread runtime; on a current-thread
//! runtime the trap is driven inline on the scheduler thread, where blocking
//! would deadlock, so the option is rejected with its typed error instead
//! (the `sni_fun` precedent).

use std::sync::Arc;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::NativeCallbackHandle;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// One certificate's path-validation event, as OTP fires it.
///
/// `{extension, _}` is intentionally absent: rustls's verifier callback does not
/// surface unknown-extension events (it either accepts the chain or fails it),
/// so DREAM cannot fire it.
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
    /// `CertificateError::ApplicationVerificationFailure` (the "application's
    /// verifier rejected this certificate" variant), except a decode failure,
    /// which is a `BadEncoding`.
    ///
    /// The resulting TLS alert atom is rustls's mapping
    /// (`ApplicationVerificationFailure -> access_denied`,
    /// `BadEncoding -> bad_certificate`), not necessarily OTP's per-`Reason`
    /// alert (`{fail, {bad_cert, _}} -> bad_certificate`,
    /// `{fail, Other} -> handshake_failure`). The handshake still aborts on
    /// `{fail,_}` as OTP does; only the alert-description atom the peer sees is
    /// DREAM's, as with the `sni_fun` and `StaplingVerifier` notes.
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
    /// The old-style bare arity-1 `fun([Reason]) -> boolean()`. OTP accepts
    /// `{verify_fun, F}` where `F` is `is_function(F, 1)` and wraps it via
    /// `ssl_config:convert_verify_fun/0` with `F` as the initial user state:
    /// on `valid`/`valid_peer` the wrap accepts WITHOUT calling `F`; on a
    /// `{bad_cert, Reason}` event it calls `F([{bad_cert, Reason}])` and maps
    /// `true -> {valid, _}` (accept/override), `false -> {fail, Reason}`
    /// (abort). The user fun is the on-VM callback; no `OtpCert` is decoded
    /// (OTP's clause ignores it) and no VM state is threaded.
    ///
    /// OTP source: `lib/ssl/src/ssl_config.erl` `opt_verify_fun/3`
    /// (`{_, UserFun} when is_function(UserFun, 1) -> {convert_verify_fun(),
    /// UserFun}`) and `convert_verify_fun/0`.
    One,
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
    /// peer certificate. Any `{fail,_}` aborts; a `{valid,_}` on the
    /// `{bad_cert,_}` arm overrides the rejection and accepts.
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
        // The bare arity-1 form has a distinct contract (OTP's
        // convert_verify_fun/0): no OtpCert decode, no VM state threaded, the
        // fun called only on the {bad_cert,_} arm with a boolean return.
        if let VerifyFunArity::One = self.arity {
            return self.event_convert_verify_fun(event, state);
        }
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
            // Handled above; the branch is unreachable but keeps the match total.
            VerifyFunArity::One => return self.event_convert_verify_fun(event, state),
        };
        let outcome = self
            .invoker
            .apply(args)
            .map_err(VerifyFunReject::Transport)?;
        interpret_outcome(outcome, &event)
    }

    /// Apply OTP's `convert_verify_fun/0` contract for a bare arity-1
    /// `verify_fun` over one path-validation event.
    ///
    /// `ssl_config:convert_verify_fun/0` wraps the user's old-style arity-1 fun
    /// so that:
    ///
    /// - `valid` / `valid_peer` -> `{valid, UserState}` WITHOUT calling the user
    ///   fun (the wrap accepts the accepted certs itself);
    /// - `{bad_cert, Reason}` -> `OldFun([{bad_cert, Reason}])`, mapping
    ///   `true -> {valid, OldFun}` (accept / override the rejection) and
    ///   `false -> {fail, {bad_cert, Reason}}` (abort).
    ///
    /// The user fun is the on-VM callback and is passed a one-element LIST
    /// holding the full `{bad_cert, Reason}` tuple, exactly as OTP's
    /// `OldFun([Reason])` does. No `OtpCert` is decoded (OTP's clauses ignore
    /// it) and no VM state is threaded (the wrap's state is the user fun, held
    /// in the invoker and constant across events).
    ///
    /// OTP source: `lib/ssl/src/ssl_config.erl` `convert_verify_fun/0`.
    fn event_convert_verify_fun(
        &self,
        event: VerifyEvent,
        state: EtfTerm,
    ) -> Result<EtfTerm, VerifyFunReject> {
        let reason = match event {
            // valid | valid_peer: {valid, UserState}, no invocation.
            VerifyEvent::Valid | VerifyEvent::ValidPeer => return Ok(state),
            VerifyEvent::BadCert(reason) => reason,
        };
        let reason_tuple = VerifyEvent::BadCert(reason).to_etf();
        // OldFun([{bad_cert, Reason}]) -- a proper one-element list.
        let arg = EtfTerm::List {
            elements: vec![reason_tuple.clone()],
            tail: Box::new(EtfTerm::Nil),
        };
        let outcome = self
            .invoker
            .apply(vec![arg])
            .map_err(VerifyFunReject::Transport)?;
        interpret_convert_outcome(outcome, reason_tuple, state)
    }
}

/// Interpret the arity-1 user fun's boolean return under
/// `ssl_config:convert_verify_fun/0`: `true -> {valid, _}` (accept, thread the
/// state unchanged), `false -> {fail, Reason}` (abort). A raise
/// (`{'EXIT', _}` from the `catch`) aborts; any other return is a `case_clause`
/// in OTP -- which propagates to `ssl_handshake`'s catch and fails the
/// handshake -- so DREAM aborts it as a bad return.
fn interpret_convert_outcome(
    outcome: EtfTerm,
    reason_tuple: EtfTerm,
    state: EtfTerm,
) -> Result<EtfTerm, VerifyFunReject> {
    match &outcome {
        EtfTerm::Atom(a) if a.as_str() == "true" => Ok(state),
        EtfTerm::Atom(a) if a.as_str() == "false" => Err(VerifyFunReject::Fail(reason_tuple)),
        EtfTerm::Tuple(t)
            if t.len() == 2 && matches!(&t[0], EtfTerm::Atom(a) if a.as_str() == "EXIT") =>
        {
            Err(VerifyFunReject::Crashed)
        }
        _ => Err(VerifyFunReject::BadReturn(outcome)),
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

/// Decode the deep OTP certificate callback value into host-owned ETF.
///
/// The selected path renders the crypto crate's typed certificate result
/// directly. The callback worker never builds or borrows a process term.
fn otp_cert_etf(der: &[u8]) -> Result<EtfTerm, String> {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        dreamvm_bif_crypto::decode_otp_certificate_deep_etf(der)
            .map_err(|_| "OTPCertificate decode failed".to_string())
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let term = dreamvm_bif_crypto::decode_otp_certificate_deep(der)
            .map_err(|_| "OTPCertificate decode failed".to_string())?;
        dream_to_etf(&term).map_err(|e| format!("OTPCertificate ETF encode failed: {e}"))
    }
}

/// Map a rustls certificate-verification error onto the OTP `{bad_cert, Reason}`
/// atom the fun sees.
///
/// Covers the common path-validation failures; an unmapped error defaults to
/// `unknown_ca` (the dominant self-signed / missing-anchor case under
/// `verify_peer`). The exact `Reason` does not change the abort decision (the
/// fun sees a `{bad_cert, _}` either way), but the mapped atoms match OTP's
/// `ssl_handshake:path_validation_alert/3` naming.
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
///
/// # Errors
///
/// Returns `Err(display)` when the user's `verify_fun` rejects the chain, or
/// when the on-VM apply itself fails. The string is the rejection rendered for
/// the test seam; the TLS path turns the same rejection into an alert.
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

/// End-to-end proof seam for the OLD-STYLE bare arity-1 `{verify_fun, F}`:
/// build a driver over the user's `fun([Reason]) -> boolean()` (ETF) and run it
/// over a presented chain, applying OTP's `convert_verify_fun/0` wrap
/// (`VerifyFunArity::One`). Returns `Ok(())` on accept or `Err(display)` on
/// reject.
///
/// Same blocking native-callback seam and multi-thread-worker requirement as
/// [`drive_verify_fun_over_chain`]; the difference is the arity-1 contract (the
/// fun runs ONLY on a `{bad_cert, _}` event, gets `[{bad_cert, Reason}]`, and
/// returns a boolean). Exposed (hidden) so an end-to-end test can drive the
/// on-VM apply of a real bare-fun `.beam` fixture.
///
/// # Errors
///
/// Returns `Err(display)` on the same two conditions as
/// [`drive_verify_fun_over_chain`], under the arity-1 contract.
#[doc(hidden)]
pub fn drive_bare_verify_fun_over_chain(
    handle: &NativeCallbackHandle,
    fun: EtfTerm,
    peer_der: &[u8],
    intermediate_ders: &[&[u8]],
    chain_valid: Result<(), &'static str>,
) -> Result<(), String> {
    let invoker = Arc::new(HandleInvoker::new(handle.clone(), fun));
    // The wrap threads no VM state; init_state is unused for arity One.
    let driver = VerifyFunDriver::new(invoker, EtfTerm::Nil, VerifyFunArity::One);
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

    // ---- Old-style bare arity-1 verify_fun (OTP convert_verify_fun/0) ----

    fn bad_cert_list(reason: &str) -> EtfTerm {
        // The single arg OTP's convert_verify_fun passes OldFun: [{bad_cert, R}].
        EtfTerm::List {
            elements: vec![EtfTerm::Tuple(vec![atom_t("bad_cert"), atom_t(reason)])],
            tail: Box::new(EtfTerm::Nil),
        }
    }

    /// A VALID chain (leaf-only) under the arity-1 wrap accepts WITHOUT ever
    /// calling the user fun -- OTP's convert_verify_fun handles `valid_peer`
    /// itself with `{valid, UserState}`.
    #[test]
    fn arity_one_valid_chain_accepts_without_invoking_fun() {
        let peer = real_cert_der("leaf.test");
        // Zero programmed outcomes: any invocation would be an "unexpected call".
        let inv = RecordingInvoker::new(vec![]);
        let driver = VerifyFunDriver::new(inv.clone(), EtfTerm::Nil, VerifyFunArity::One);

        driver
            .run(&peer, &[], Ok(()))
            .expect("a valid chain accepts without calling the arity-1 fun");
        assert!(
            inv.arg_vecs().is_empty(),
            "the arity-1 fun must NOT be called on a valid chain"
        );
    }

    /// A VALID multi-cert chain likewise never calls the fun (each CA + the peer
    /// is accepted by the wrap directly).
    #[test]
    fn arity_one_valid_multi_cert_chain_never_invokes_fun() {
        let peer = real_cert_der("leaf.test");
        let ca = real_cert_der("ca.test");
        let inv = RecordingInvoker::new(vec![]);
        let driver = VerifyFunDriver::new(inv.clone(), EtfTerm::Nil, VerifyFunArity::One);

        driver
            .run(&peer, &[ca.as_slice()], Ok(()))
            .expect("a valid 2-cert chain accepts without invoking the fun");
        assert!(inv.arg_vecs().is_empty(), "no invocation on a valid chain");
    }

    /// On a REJECTED chain the wrap calls `OldFun([{bad_cert, Reason}])`; a
    /// `true` return OVERRIDES the rejection and accepts. Proves the arg shape
    /// (a one-element list holding the bad_cert tuple) and the boolean mapping.
    #[test]
    fn arity_one_bad_cert_true_overrides_accepts() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![atom_t("true")]);
        let driver = VerifyFunDriver::new(inv.clone(), EtfTerm::Nil, VerifyFunArity::One);

        driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect("a `true` return overrides the bad_cert rejection -> accept");

        let args = inv.arg_vecs();
        assert_eq!(args.len(), 1, "the fun is called once on the bad_cert arm");
        assert_eq!(args[0].len(), 1, "the arity-1 fun gets a single argument");
        assert_eq!(
            args[0][0],
            bad_cert_list("unknown_ca"),
            "the argument is `[{{bad_cert, Reason}}]`"
        );
    }

    /// A `false` return CONFIRMS the rejection: OTP maps it to
    /// `{fail, {bad_cert, Reason}}`, which aborts the handshake.
    #[test]
    fn arity_one_bad_cert_false_aborts() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![atom_t("false")]);
        let driver = VerifyFunDriver::new(inv, EtfTerm::Nil, VerifyFunArity::One);

        let rej = driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect_err("a `false` return must abort");
        match rej {
            VerifyFunReject::Fail(reason) => assert_eq!(
                reason,
                EtfTerm::Tuple(vec![atom_t("bad_cert"), atom_t("unknown_ca")]),
                "the fail reason is the full {{bad_cert, Reason}} tuple"
            ),
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    /// A crashed bare fun (`catch` -> `{'EXIT', _}`) aborts.
    #[test]
    fn arity_one_crashed_fun_aborts() {
        let peer = real_cert_der("leaf.test");
        let exit = EtfTerm::Tuple(vec![atom_t("EXIT"), atom_t("badmatch")]);
        let inv = RecordingInvoker::new(vec![exit]);
        let driver = VerifyFunDriver::new(inv, EtfTerm::Nil, VerifyFunArity::One);

        let rej = driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect_err("a crashed bare fun aborts");
        assert!(matches!(rej, VerifyFunReject::Crashed));
    }

    /// A non-boolean return is a `case_clause` in OTP's convert_verify_fun (it
    /// only matches `true`/`false`), which fails the handshake -> DREAM treats
    /// it as a bad return (abort).
    #[test]
    fn arity_one_non_boolean_return_is_bad_return() {
        let peer = real_cert_der("leaf.test");
        let inv = RecordingInvoker::new(vec![atom_t("maybe")]);
        let driver = VerifyFunDriver::new(inv, EtfTerm::Nil, VerifyFunArity::One);

        let rej = driver
            .run(&peer, &[], Err("unknown_ca"))
            .expect_err("a non-boolean return aborts");
        assert!(matches!(rej, VerifyFunReject::BadReturn(_)));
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
