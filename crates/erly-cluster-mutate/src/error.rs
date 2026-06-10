//! Error types for `erly-cluster-mutate`.
//!
//! Three error enumerations cover the three failure domains:
//! - [`MutateError`]: failures building an RPC request (encode-side).
//! - [`ReplyParseError`]: failures decoding an OTP reply term.
//! - [`SessionError`]: failures in the [`crate::MutateSession`] drive loop
//!   (adapter, timeout, nodedown, plus both of the above).

use std::fmt;

use erly_erldist::NodeDownReason;
use erly_rpc::SpawnNotNegotiated;

/// A lightweight printable summary of an unexpected ETF term.
///
/// Re-exported from `erly_etf` (canonical location per CLAUDE.md pitfall;
/// no local copy).
pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// MutateError
// ---------------------------------------------------------------------------

/// Errors returned when building a mutation RPC request.
///
/// Covers only the encode side: invalid arguments or an `Rpc::call`
/// encode failure. Wire-level and application-level errors live in
/// [`SessionError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutateError {
    /// A caller-supplied argument failed validation.
    InvalidArgument {
        /// Human-readable explanation of what was invalid.
        reason: &'static str,
    },
    /// The `erly-rpc` state machine failed to encode the request
    /// because spawn was not negotiated for this connection.
    Encode(SpawnNotNegotiated),
}

impl fmt::Display for MutateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument { reason } => write!(f, "invalid argument: {reason}"),
            Self::Encode(e) => write!(f, "RPC encode failed: {e}"),
        }
    }
}

impl std::error::Error for MutateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(e) => Some(e),
            Self::InvalidArgument { .. } => None,
        }
    }
}

// ---------------------------------------------------------------------------
// ReplyParseError
// ---------------------------------------------------------------------------

/// Errors returned when decoding an OTP reply term.
///
/// Every variant carries enough context for the caller to produce useful
/// diagnostics without embedding full term dumps. Not `Clone` / `PartialEq`
/// because the delegated codec variants (`CodeCodec`, `SupervisorCodec`)
/// carry typed sources from `erly-code` and `erly-supervisor` which are
/// `Debug`-only (typed-source preservation per ADR 0017 and CLAUDE.md's
/// "stringifying a typed error" pitfall).
#[derive(Debug)]
pub enum ReplyParseError {
    /// The reply had a shape we did not expect.
    UnexpectedShape {
        /// Human-readable description of what was being parsed.
        context: &'static str,
        /// A lightweight description of the term that was actually seen.
        got: TermDescription,
    },
    /// An atom in the reply could not be constructed from its bytes.
    BadAtomConstruction {
        /// The underlying atom construction error.
        source: erly_symbols::AtomError,
    },
    /// The remote call raised `badarg` (e.g. no such process, bad flag value).
    BadArg {
        /// The call site label.
        call: &'static str,
        /// A lightweight description of the reason term.
        reason: TermDescription,
    },
    /// The remote call failed because no such process exists.
    NoSuchProcess {
        /// The call site label.
        call: &'static str,
    },
    /// The remote call failed because the named application is not started.
    NoSuchApplication {
        /// The call site label.
        call: &'static str,
    },
    /// The remote call failed because the application is already started.
    AlreadyStarted {
        /// The application atom that was already started.
        app: erly_symbols::Atom,
    },
    /// The remote call failed because the name is already registered.
    AlreadyRegistered {
        /// The atom name that was already registered.
        name: erly_symbols::Atom,
    },
    /// The reply was a `{badrpc, Reason}` envelope.
    ///
    /// This is detected at the per-verb parser level before the success
    /// path; the `Reason` term is preserved for diagnostics.
    BadRpc {
        /// The call site label.
        call: &'static str,
        /// The raw reason term from the `{badrpc, Reason}` envelope.
        reason: Box<erly_etf::Term>,
    },
    /// The delegated `erly-code` codec returned a decode error.
    ///
    /// The typed source preserves the codec's full diagnostic context
    /// (`call`, `got`, `key`, etc.) and chains via `source()` so consumers
    /// can downcast / pattern-match on `erly_code::CodeError`.
    CodeCodec(erly_code::CodeError),
    /// The delegated `erly-supervisor` codec returned a decode error.
    ///
    /// The typed source preserves the codec's full diagnostic context and
    /// chains via `source()` so consumers can downcast / pattern-match on
    /// `erly_supervisor::SupervisorError`.
    SupervisorCodec(erly_supervisor::SupervisorError),
}

impl fmt::Display for ReplyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedShape { context, got } => {
                write!(f, "unexpected reply shape in {context}: got {got}")
            }
            Self::BadAtomConstruction { source } => {
                write!(f, "bad atom in reply: {source}")
            }
            Self::BadArg { call, reason } => {
                write!(f, "{call} returned badarg: {reason}")
            }
            Self::NoSuchProcess { call } => {
                write!(f, "{call}: no such process")
            }
            Self::NoSuchApplication { call } => {
                write!(f, "{call}: no such application")
            }
            Self::AlreadyStarted { app } => {
                write!(f, "application {} is already started", app.as_str())
            }
            Self::AlreadyRegistered { name } => {
                write!(f, "name {} is already registered", name.as_str())
            }
            Self::BadRpc { call, reason } => {
                write!(f, "{call} returned {{badrpc, {reason:?}}}")
            }
            Self::CodeCodec(e) => write!(f, "code codec error: {e}"),
            Self::SupervisorCodec(e) => write!(f, "supervisor codec error: {e}"),
        }
    }
}

impl std::error::Error for ReplyParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BadAtomConstruction { source } => Some(source),
            Self::CodeCodec(e) => Some(e),
            Self::SupervisorCodec(e) => Some(e),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// SessionError
// ---------------------------------------------------------------------------

/// Errors returned by [`crate::MutateSession`] drive methods.
///
/// Not `Clone` / `PartialEq`: the `BadReply` variant transitively carries
/// the typed codec sources from `ReplyParseError::{CodeCodec, SupervisorCodec}`.
#[derive(Debug)]
pub enum SessionError<E> {
    /// An error building the mutation request.
    Mutate(MutateError),
    /// The transport adapter returned an error.
    Adapter(E),
    /// The per-call timeout elapsed before a reply arrived.
    Timeout,
    /// A reply arrived but the parser rejected it.
    BadReply {
        /// The underlying parse error.
        reason: ReplyParseError,
    },
    /// The remote call returned `{badrpc, Reason}`.
    BadRpc(erly_etf::Term),
    /// The underlying connection was lost.
    NodeDown {
        /// The dist-layer close reason; `None` if no `Closed` was seen.
        reason: Option<NodeDownReason>,
    },
}

impl<E: fmt::Display> fmt::Display for SessionError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mutate(e) => write!(f, "mutation request error: {e}"),
            Self::Adapter(e) => write!(f, "adapter error: {e}"),
            Self::Timeout => write!(f, "timeout waiting for RPC reply"),
            Self::BadReply { reason } => write!(f, "reply parse error: {reason}"),
            Self::BadRpc(term) => write!(f, "remote RPC error: {{badrpc, {term:?}}}"),
            Self::NodeDown { reason: Some(r) } => {
                write!(f, "node down: pending RPC id became unknown ({r:?})")
            }
            Self::NodeDown { reason: None } => {
                write!(f, "node down: pending RPC id became unknown")
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for SessionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mutate(e) => Some(e),
            Self::Adapter(e) => Some(e),
            Self::BadReply { reason } => Some(reason),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Term description helper
// ---------------------------------------------------------------------------

/// Convert a `&Term` reference into a `TermDescription` for error messages.
///
/// Re-export of the canonical implementation in `erly_etf`.
pub(crate) use erly_etf::describe_term;

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_rpc::SpawnNotNegotiated;

    #[test]
    fn mutate_error_display_invalid_argument() {
        let e = MutateError::InvalidArgument {
            reason: "test reason",
        };
        let s = format!("{e}");
        assert!(s.contains("test reason"), "got: {s}");
    }

    #[test]
    fn mutate_error_display_encode() {
        let e = MutateError::Encode(SpawnNotNegotiated);
        let s = format!("{e}");
        assert!(s.contains("RPC encode"), "got: {s}");
    }

    #[test]
    fn session_error_timeout_display() {
        let e: SessionError<MutateError> = SessionError::Timeout;
        let s = format!("{e}");
        assert!(s.contains("timeout"), "got: {s}");
    }

    #[test]
    fn session_error_nodedown_with_reason() {
        let e: SessionError<MutateError> = SessionError::NodeDown {
            reason: Some(NodeDownReason::NetTickTimeout),
        };
        let s = format!("{e}");
        assert!(s.contains("NetTickTimeout"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_already_started_display() {
        let app = erly_symbols::Atom::from_utf8(b"kernel").unwrap();
        let e = ReplyParseError::AlreadyStarted { app };
        let s = format!("{e}");
        assert!(s.contains("kernel"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_bad_rpc_display() {
        let e = ReplyParseError::BadRpc {
            call: "test_call",
            reason: Box::new(erly_etf::Term::Nil),
        };
        let s = format!("{e}");
        assert!(s.contains("test_call"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_unexpected_shape_display() {
        let e = ReplyParseError::UnexpectedShape {
            context: "test_ctx",
            got: erly_etf::TermDescription::Integer(7),
        };
        let s = format!("{e}");
        assert!(s.contains("test_ctx"), "got: {s}");
        assert!(s.contains("integer 7"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_bad_atom_construction_chains_source() {
        let raw = vec![0xFFu8; 256];
        // Construct an AtomError by exceeding the 255-byte limit.
        let atom_err = erly_symbols::Atom::from_utf8(&raw).expect_err("256 bytes is too long");
        let e = ReplyParseError::BadAtomConstruction { source: atom_err };
        let s = format!("{e}");
        assert!(s.contains("bad atom"), "got: {s}");
        // Source chain preserved -- callers can downcast to AtomError.
        assert!(
            std::error::Error::source(&e).is_some(),
            "expected source chain"
        );
    }

    #[test]
    fn reply_parse_error_no_such_process_display() {
        let e = ReplyParseError::NoSuchProcess {
            call: "erlang:suspend_process/1",
        };
        let s = format!("{e}");
        assert!(s.contains("suspend_process"), "got: {s}");
        assert!(s.contains("no such process"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_no_such_application_display() {
        let e = ReplyParseError::NoSuchApplication {
            call: "application:stop/1",
        };
        let s = format!("{e}");
        assert!(s.contains("application:stop"), "got: {s}");
        assert!(s.contains("no such application"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_already_registered_display() {
        let name = erly_symbols::Atom::from_utf8(b"my_server").unwrap();
        let e = ReplyParseError::AlreadyRegistered { name };
        let s = format!("{e}");
        assert!(s.contains("my_server"), "got: {s}");
        assert!(s.contains("already registered"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_bad_arg_display() {
        let e = ReplyParseError::BadArg {
            call: "erlang:register/2",
            reason: erly_etf::TermDescription::Atom("system_reserved".to_owned()),
        };
        let s = format!("{e}");
        assert!(s.contains("erlang:register/2"), "got: {s}");
        assert!(s.contains("badarg"), "got: {s}");
    }

    #[test]
    fn reply_parse_error_code_codec_chains_source() {
        let inner = erly_code::CodeError::UnexpectedReply {
            call: "code:purge",
            got: erly_etf::TermDescription::Integer(42),
        };
        let e = ReplyParseError::CodeCodec(inner);
        let s = format!("{e}");
        assert!(s.contains("code codec error"), "got: {s}");
        // Source chain present: consumers can downcast to CodeError.
        let src = std::error::Error::source(&e).expect("source chain present");
        assert!(src.downcast_ref::<erly_code::CodeError>().is_some());
    }

    #[test]
    fn reply_parse_error_supervisor_codec_chains_source() {
        let inner = erly_supervisor::SupervisorError::DecodeChild {
            call: "supervisor:which_children",
            got: erly_etf::TermDescription::Integer(7),
        };
        let e = ReplyParseError::SupervisorCodec(inner);
        let s = format!("{e}");
        assert!(s.contains("supervisor codec error"), "got: {s}");
        let src = std::error::Error::source(&e).expect("source chain present");
        assert!(
            src.downcast_ref::<erly_supervisor::SupervisorError>()
                .is_some()
        );
    }
}
