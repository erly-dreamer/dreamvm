//! Error type for the sans-io application-runtime codec.
//!
//! The sans-io error captures reply-interpretation failures: decoder shape
//! mismatches and the peer's `{badrpc, _}` envelope. The request encoders
//! are infallible. The live drive loops' transport failures (Connect,
//! Adapter, RpcTimeout, NodeDown) live in the feature-gated clients
//! `erly_inspect::app_runtime::blocking::AppRuntimeClientError` (feature
//! `blocking`) and `erly_inspect::app_runtime::tokio::AppRuntimeClientError`
//! (feature `tokio`), each of which wraps this type.

use erly_etf::Term;

use crate::app_runtime::keys::ApplicationKey;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// ErrorKey
// ---------------------------------------------------------------------------

/// Identifies which key family produced a decode error.
///
/// Cheap to clone; carried inside `AppRuntimeError::DecodeKey`
/// (and the live wrapping clients' `DecodeKey` variants in
/// `crate::app_runtime::blocking` and `crate::app_runtime::tokio`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKey {
    /// Error decoding an application-list reply entry. `which_applications`
    /// and `loaded_applications` share one wire shape, so the row decoder
    /// is the same function.
    ApplicationList,
    /// Error decoding a `get_all_env` reply entry.
    GetAllEnv,
    /// Error decoding the value for a specific `get_all_key` spec-key.
    GetAllKey(ApplicationKey),
    /// Error decoding the outer `{ok, [...]} | undefined` shape of
    /// `get_all_key`.
    GetAllKeyShape,
    /// Error decoding a `get_application` reply.
    GetApplication,
    /// Error decoding the value for a specific `get_key` call.
    GetKey(ApplicationKey),
    /// Error decoding the `Started` list in an `ensure_all_started` reply,
    /// or the `AppName` half of its `{error, {AppName, Reason}}` shape.
    EnsureAllStarted,
}

// ---------------------------------------------------------------------------
// AppRuntimeError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `application` module's
/// RPC surface.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`, `DecodeKey`) and the peer's
/// `{badrpc, _}` envelope (`BadRpc`). The feature-gated live clients wrap
/// these; see the module overview.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppRuntimeError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's public `rpc:call/4` delegates to `erpc:call/5`
    /// (`rpc.erl::call/5`, lines 492-493) and maps the failure through
    /// `rpcify_exception/2`: an unreachable peer becomes the `nodedown`
    /// atom (lines 554-555), remote exits become `{'EXIT', ...}` terms.
    /// The classic `rex` server path wraps a crash of the executed call
    /// the same way (`rpc.erl::execute_call/3`, lines 306-323); that is
    /// the path a `{call, ...}` request over the distribution takes. The
    /// `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape that is not a badrpc envelope.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Reply decoder rejected the reply: the reply arrived, but its outer
    /// shape (the entry list or an envelope) or a specific key's value did
    /// not match the declared shape.
    #[error("decode failed for key {key:?} in {call}: {got}")]
    DecodeKey {
        /// The remote call whose reply contained the bad value.
        call: &'static str,
        /// Which key family and key produced the error.
        key: ErrorKey,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// An `application` mutation function returned `{error, Reason}` --
    /// a real (non-badrpc) failure reported by `application_controller`.
    ///
    /// `Reason` is `term()` in every covered mutation's OTP spec (not a
    /// small closed set: `{already_loaded, Name}`, `{not_started, App}`,
    /// `{bad_application, App}`, and other shapes all occur), so it is
    /// carried verbatim rather than typed into a per-reason enum.
    ///
    /// Covers `load/1`, `unload/1`, `start/1,2`, `stop/1`,
    /// `ensure_started/1,2`, `permit/2`.
    #[error("{call} failed: {{error, {reason:?}}}")]
    MutationFailed {
        /// The remote call that returned the error tuple.
        call: &'static str,
        /// The `Reason` term from `{error, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// `ensure_all_started/1,2,3` failed partway through with
    /// `{error, {AppName, Reason}}`: `AppName` identifies the
    /// application that failed to load or start, a requested application
    /// or one of its dependencies.
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_all_started/2`
    /// spec, lines 310-314 (`AppReason :: {atom(), term()}`).
    #[error("ensure_all_started failed starting {app}: {reason:?}")]
    EnsureAllStartedFailed {
        /// The remote call that returned the error tuple.
        call: &'static str,
        /// The application that failed to start.
        app: erly_symbols::Atom,
        /// The failure reason for that application.
        reason: Box<Term>,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = AppRuntimeError::UnexpectedReply {
            call: "application:which_applications",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:which_applications"), "{msg}");
    }

    #[test]
    fn decode_key_which_applications_displays() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:which_applications",
            key: ErrorKey::ApplicationList,
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:which_applications"), "{msg}");
        assert!(msg.contains("ApplicationList"), "{msg}");
        assert!(msg.contains("garbage"), "{msg}");
    }

    #[test]
    fn decode_key_get_all_key_displays_variant() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:get_all_key",
            key: ErrorKey::GetAllKey(ApplicationKey::Vsn),
            got: TermDescription::Integer(42),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:get_all_key"), "{msg}");
        assert!(msg.contains("Vsn"), "{msg}");
    }

    #[test]
    fn decode_key_get_all_key_shape_displays() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:get_all_key",
            key: ErrorKey::GetAllKeyShape,
            got: TermDescription::List { length: 0 },
        };
        let msg = err.to_string();
        assert!(msg.contains("GetAllKeyShape"), "{msg}");
    }

    #[test]
    fn decode_key_get_application_displays() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:get_application",
            key: ErrorKey::GetApplication,
            got: TermDescription::Tuple(3),
        };
        let msg = err.to_string();
        assert!(msg.contains("GetApplication"), "{msg}");
    }

    #[test]
    fn decode_key_get_key_displays_variant() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:get_key",
            key: ErrorKey::GetKey(ApplicationKey::MaxP),
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("MaxP"), "{msg}");
    }

    #[test]
    fn app_runtime_error_clone_and_eq() {
        let a = AppRuntimeError::UnexpectedReply {
            call: "application:which_applications",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = AppRuntimeError::DecodeKey {
            call: "application:which_applications",
            key: ErrorKey::ApplicationList,
            got: TermDescription::Atom("garbage".to_owned()),
        };
        assert_ne!(a, c);
    }

    #[test]
    fn mutation_failed_displays_call_and_reason() {
        let err = AppRuntimeError::MutationFailed {
            call: "application:start",
            reason: Box::new(Term::Tuple(vec![
                Term::Atom(Atom::known("not_started")),
                Term::Atom(Atom::known("kernel")),
            ])),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:start"), "{msg}");
        assert!(msg.contains("not_started"), "{msg}");
    }

    #[test]
    fn ensure_all_started_failed_displays_app_and_reason() {
        let err = AppRuntimeError::EnsureAllStartedFailed {
            call: "application:ensure_all_started",
            app: Atom::known("crypto"),
            reason: Box::new(Term::Atom(Atom::known("bad_application"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("crypto"), "{msg}");
        assert!(msg.contains("bad_application"), "{msg}");
    }

    #[test]
    fn decode_key_ensure_all_started_displays_variant() {
        let err = AppRuntimeError::DecodeKey {
            call: "application:ensure_all_started",
            key: ErrorKey::EnsureAllStarted,
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("EnsureAllStarted"), "{msg}");
    }
}
