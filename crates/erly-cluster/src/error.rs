//! Error types for `erly-cluster`.
//!
//! Three error enumerations cover the three failure domains:
//! - [`ClusterError`]: failures building an RPC request (encode-side).
//! - [`ReplyParseError`]: failures decoding an OTP reply term.
//! - [`SessionError`]: failures in the [`crate::Session`] drive loop
//!   (adapter, timeout, nodedown, plus both of the above).

use std::fmt;

use erly_erldist::NodeDownReason;
use erly_global::GlobalError;
use erly_net_kernel::NetKernelError;
use erly_rpc::SpawnNotNegotiated;

/// A lightweight printable summary of an unexpected ETF term.
///
/// Keeps error messages readable: `UnexpectedShape` carries a
/// `TermDescription` rather than the full decoded term, which may be
/// arbitrarily large.
///
/// Mirrors the convention used in `erly-erl-ast`, defined locally
/// to avoid a cross-layer dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermDescription {
    /// An atom, with its string value.
    Atom(String),
    /// A small unsigned integer (SmallInteger / Integer variants).
    Integer,
    /// A floating-point value.
    Float,
    /// A tuple with the given arity.
    Tuple {
        /// Number of elements in the tuple.
        arity: usize,
    },
    /// A list with the given number of elements in its head.
    List {
        /// Number of elements in the list head.
        length: usize,
    },
    /// The empty list `[]`.
    Nil,
    /// A map with the given number of entries.
    Map {
        /// Number of key-value pairs in the map.
        entries: usize,
    },
    /// A native record with the given field count.
    NativeRecord {
        /// Number of fields.
        fields: usize,
    },
    /// A binary with the given byte count.
    Binary {
        /// Number of bytes in the binary.
        bytes: usize,
    },
    /// A process identifier.
    Pid,
    /// A reference.
    Reference,
    /// A port.
    Port,
    /// A big integer.
    BigInt,
    /// A fun / export reference.
    Fun,
    /// A bit binary.
    BitBinary,
    /// An unresolved `ATOM_CACHE_REF` index.
    ///
    /// The dist layer is supposed to resolve atom cache references against
    /// the per-message attab before any term reaches this layer; arrival
    /// here means an upstream invariant was violated. Surfaced as a
    /// diagnostic value (rather than panicking) so the error-reporting
    /// path stays alive and the original `ReplyParseError` reaches the
    /// caller intact.
    AtomCacheRef {
        /// The unresolved cache index.
        index: u8,
    },
    /// Something else not listed above.
    Other,
}

impl fmt::Display for TermDescription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atom(s) => write!(f, "atom({s:?})"),
            Self::Integer => write!(f, "integer"),
            Self::Float => write!(f, "float"),
            Self::Tuple { arity } => write!(f, "tuple/{arity}"),
            Self::List { length } => write!(f, "list({length})"),
            Self::Nil => write!(f, "nil"),
            Self::Map { entries } => write!(f, "map({entries})"),
            Self::NativeRecord { fields } => write!(f, "native_record({fields})"),
            Self::Binary { bytes } => write!(f, "binary({bytes})"),
            Self::Pid => write!(f, "pid"),
            Self::Reference => write!(f, "reference"),
            Self::Port => write!(f, "port"),
            Self::BigInt => write!(f, "bigint"),
            Self::Fun => write!(f, "fun"),
            Self::BitBinary => write!(f, "bitbinary"),
            Self::AtomCacheRef { index } => write!(f, "atom_cache_ref({index})"),
            Self::Other => write!(f, "other"),
        }
    }
}

/// Convert a reference to a `Term` into a `TermDescription` for error messages.
pub(crate) fn describe_term(t: &erly_etf::Term) -> TermDescription {
    use erly_etf::Term;
    match t {
        Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
        Term::SmallInteger(_) | Term::Integer(_) => TermDescription::Integer,
        Term::BigInt(_) => TermDescription::BigInt,
        Term::Float(_) => TermDescription::Float,
        Term::Tuple(elems) => TermDescription::Tuple { arity: elems.len() },
        Term::List { elements, .. } => TermDescription::List {
            length: elements.len(),
        },
        Term::Nil => TermDescription::Nil,
        Term::Map(pairs) => TermDescription::Map {
            entries: pairs.len(),
        },
        Term::NativeRecord(record) => TermDescription::NativeRecord {
            fields: record.fields.len(),
        },
        Term::Binary(bytes) => TermDescription::Binary { bytes: bytes.len() },
        Term::Pid(_) => TermDescription::Pid,
        Term::Reference(_) => TermDescription::Reference,
        Term::Port(_) => TermDescription::Port,
        Term::BitBinary(_) => TermDescription::BitBinary,
        Term::Export(_) | Term::NewFun(_) => TermDescription::Fun,
        // Distribution-layer artifact: cluster RPC calls go through the
        // erldist Connection, which resolves ATOM_CACHE_REF in the body
        // against the per-message attab before any term reaches this layer.
        // Arrival here means an upstream invariant was violated -- surface
        // a typed diagnostic value rather than panicking on the error-
        // reporting path so the underlying ReplyParseError still reaches
        // the caller.
        Term::AtomCacheRef(index) => TermDescription::AtomCacheRef { index: *index },
    }
}

// ---------------------------------------------------------------------------
// ClusterError
// ---------------------------------------------------------------------------

/// Errors returned when building a cluster RPC request.
///
/// This covers only the encode side: invalid arguments or an `Rpc::call`
/// encode failure. Wire-level and application-level errors live in
/// [`SessionError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterError {
    /// A caller-supplied argument failed validation.
    ///
    /// `reason` is a human-readable static string naming the constraint.
    InvalidArgument {
        /// Human-readable explanation of what was invalid.
        reason: &'static str,
    },
    /// The `erly-rpc` state machine failed to encode the request
    /// because spawn was not negotiated for this connection.
    Encode(SpawnNotNegotiated),
    /// A companion-library module is required for this verb but was not found
    /// on the peer node.
    ///
    /// The `module` field names the absent module (e.g. `erly_companion`).
    /// Load the companion via `erly-anchor` before calling companion-backed
    /// verbs.
    CompanionRequired {
        /// The atom name of the absent companion module.
        module: erly_symbols::Atom,
    },
}

impl fmt::Display for ClusterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument { reason } => {
                write!(f, "invalid argument: {reason}")
            }
            Self::Encode(e) => {
                write!(f, "RPC encode failed: {e}")
            }
            Self::CompanionRequired { module } => {
                write!(
                    f,
                    "companion module `{}` is not loaded on the peer node",
                    module.as_str()
                )
            }
        }
    }
}

impl std::error::Error for ClusterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(e) => Some(e),
            Self::InvalidArgument { .. } | Self::CompanionRequired { .. } => None,
        }
    }
}

// ---------------------------------------------------------------------------
// ReplyParseError
// ---------------------------------------------------------------------------

/// Errors returned when decoding an OTP reply term.
///
/// Every variant carries a `context: &'static str` naming the
/// parser + field that failed, so the caller can produce useful
/// diagnostics without including full term dumps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyParseError {
    /// The reply had a shape we did not expect (wrong arity, wrong
    /// atom key, missing field, etc.).
    UnexpectedShape {
        /// Human-readable description of what we were parsing when the
        /// unexpected shape was encountered.
        context: &'static str,
        /// A lightweight description of the term that was actually seen.
        got: TermDescription,
    },
    /// An atom in the reply could not be constructed from its bytes.
    ///
    /// Surfaced when the reply contains an atom whose byte representation
    /// violates `erly-symbols`' invariants (length > 255, invalid UTF-8).
    BadAtomConstruction {
        /// The underlying atom construction error.
        source: erly_symbols::AtomError,
    },
    /// A byte sequence that should decode as UTF-8 or Latin-1 text did
    /// not decode cleanly.
    EncodingMismatch {
        /// Human-readable description of the field that failed to decode.
        context: &'static str,
    },
    /// The `net_kernel` codec rejected the reply.
    ///
    /// Wraps `NetKernelError` from the `erly-net-kernel` sans-io codec so
    /// the typed source is preserved and the caller can inspect or downcast.
    NetKernel(NetKernelError),
    /// The `global` codec rejected the reply.
    ///
    /// Wraps `GlobalError` from the `erly-global` sans-io codec so the
    /// typed source is preserved and the caller can inspect or downcast.
    Global(GlobalError),
    /// A companion or BIF reply carrying a documented `{error, Reason}`
    /// payload.
    ///
    /// The `Reason` term is described (not embedded) to keep the error
    /// small; the term itself is dropped after construction. Callers can
    /// distinguish this from `UnexpectedShape` (malformed wire) because
    /// here the reply was well-formed -- the remote end said it failed.
    RemoteError {
        /// Human-readable description of the call that returned the error.
        context: &'static str,
        /// A lightweight description of the `Reason` term.
        reason: TermDescription,
    },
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
            Self::EncodingMismatch { context } => {
                write!(f, "encoding mismatch in {context}: expected valid UTF-8")
            }
            Self::NetKernel(e) => write!(f, "net_kernel codec error: {e}"),
            Self::Global(e) => write!(f, "global codec error: {e}"),
            Self::RemoteError { context, reason } => {
                write!(f, "remote {context} returned {{error, {reason}}}")
            }
        }
    }
}

impl std::error::Error for ReplyParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BadAtomConstruction { source } => Some(source),
            Self::NetKernel(e) => Some(e),
            Self::Global(e) => Some(e),
            Self::UnexpectedShape { .. }
            | Self::EncodingMismatch { .. }
            | Self::RemoteError { .. } => None,
        }
    }
}

impl From<NetKernelError> for ReplyParseError {
    fn from(e: NetKernelError) -> Self {
        ReplyParseError::NetKernel(e)
    }
}

impl From<GlobalError> for ReplyParseError {
    fn from(e: GlobalError) -> Self {
        ReplyParseError::Global(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_rpc::SpawnNotNegotiated;
    use erly_symbols::AtomError;

    #[test]
    fn cluster_error_clone_and_eq() {
        let a = ClusterError::InvalidArgument {
            reason: "test reason",
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = ClusterError::Encode(SpawnNotNegotiated);
        let d = c.clone();
        assert_eq!(c, d);

        assert_ne!(a, c);
    }

    #[test]
    fn reply_parse_error_clone_and_eq() {
        let a = ReplyParseError::EncodingMismatch {
            context: "cluster:some_field",
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = ReplyParseError::BadAtomConstruction {
            source: AtomError::TooLong,
        };
        let d = c.clone();
        assert_eq!(c, d);

        assert_ne!(a, c);
    }

    #[test]
    fn session_error_clone_and_eq() {
        let a: SessionError<ClusterError> = SessionError::Timeout;
        let b = a.clone();
        assert_eq!(a, b);

        let c: SessionError<ClusterError> = SessionError::NodeDown { reason: None };
        assert_ne!(a, c);
    }

    #[test]
    fn describe_term_atom_cache_ref_does_not_panic() {
        // Distribution-layer invariant: atom cache refs are resolved before
        // any term reaches the cluster layer. If the invariant ever breaks,
        // the error-reporting path must surface a diagnostic value rather
        // than panicking and destroying the original ReplyParseError.
        let t = erly_etf::Term::AtomCacheRef(7);
        assert_eq!(
            describe_term(&t),
            TermDescription::AtomCacheRef { index: 7 }
        );
    }

    #[test]
    fn session_error_nodedown_carries_reason() {
        let nd: SessionError<ClusterError> = SessionError::NodeDown {
            reason: Some(NodeDownReason::NetTickTimeout),
        };
        let s = format!("{nd}");
        assert!(s.contains("NetTickTimeout"), "got: {s}");
    }
}

// ---------------------------------------------------------------------------
// SessionError
// ---------------------------------------------------------------------------

/// Errors returned by [`crate::Session`] drive methods.
///
/// Wraps all three failure domains: cluster (encode), adapter (transport),
/// and reply parse (decode). Adds `Timeout` and `NodeDown` for the
/// drive-loop's own failure modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError<E> {
    /// An error building the cluster request.
    Cluster(ClusterError),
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
    ///
    /// Carries the `Reason` term verbatim. Surfaces when the remote node's
    /// `rex` process could not execute the call (node not reachable,
    /// function not found, exception in the callee, etc.).
    BadRpc(erly_etf::Term),
    /// The RPC state machine returned `Status::Unknown` for a pending id
    /// that should still be in flight; this indicates the underlying
    /// connection was lost.
    ///
    /// `reason` carries the OTP-`nodedown_reason`-faithful coarse cause
    /// observed from the [`erly_erldist::DistEvent::Closed`] event that
    /// purged the pending entry. `None` if the drive loop hit
    /// `Status::Unknown` without seeing a `Closed` event in the current
    /// poll's event batch -- defensive, should not occur under the
    /// current state-machine invariants.
    NodeDown {
        /// The dist-layer close reason captured from the observed `Closed`
        /// event; `None` if no `Closed` was seen in the same poll batch.
        reason: Option<NodeDownReason>,
    },
}

impl<E: fmt::Display> fmt::Display for SessionError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cluster(e) => write!(f, "cluster request error: {e}"),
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
            Self::Cluster(e) => Some(e),
            Self::Adapter(e) => Some(e),
            Self::BadReply { reason } => Some(reason),
            _ => None,
        }
    }
}
