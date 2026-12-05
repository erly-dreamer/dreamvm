//! Error types for `erly_inspect::cluster`.
//!
//! Three error enumerations cover the three failure domains:
//! - [`ClusterError`]: failures building an RPC request (encode-side).
//! - [`ReplyParseError`]: failures decoding an OTP reply term.
//! - [`SessionError`]: failures in the [`crate::cluster::Session`] drive loop
//!   (adapter, timeout, nodedown, plus both of the above).

use std::fmt;

use crate::deps::erly_erldist::NodeDownReason;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::global::GlobalError;
use crate::net_kernel::NetKernelError;
use erly_symbols::NodeNameError;

/// A lightweight printable summary of an unexpected ETF term.
///
/// Keeps error messages readable: `UnexpectedShape` carries a
/// `TermDescription` rather than the full decoded term, which may be
/// arbitrarily large.
///
/// Mirrors the diagnostic convention used across the erly crates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermDescription {
    /// An atom, with its string value.
    Atom(String),
    /// A non-big integer (`SmallInteger` / `Integer` variants); the
    /// `Integer` carrier is signed, so the value may be negative.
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
    }
}

// ---------------------------------------------------------------------------
// ClusterError
// ---------------------------------------------------------------------------

/// Errors returned when building a cluster RPC request locally.
///
/// This covers request construction and local preflight: invalid
/// arguments, an `Rpc::call` encode failure, value-range checks
/// (`SystemFlagValueOverflow`, `NestedNodeFilter`), and the companion
/// availability check (`CompanionRequired`). Wire-level and
/// application-level errors live in [`SessionError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterError {
    /// A caller-supplied argument failed validation.
    ///
    /// `reason` is a human-readable static string naming the constraint.
    InvalidArgument {
        /// Human-readable explanation of what was invalid.
        reason: &'static str,
    },
    /// The `erly-dist` state machine failed to encode the request
    /// because spawn was not negotiated for this connection.
    Encode(SpawnNotNegotiated),
    /// A companion-library module is required for this verb but was not found
    /// on the peer node.
    ///
    /// The `module` field names the absent module (e.g. `erly_companion`).
    /// Load the companion via `erly_inspect::anchor` before calling companion-backed
    /// verbs.
    CompanionRequired {
        /// The atom name of the absent companion module.
        module: erly_symbols::Atom,
    },
    /// A `system_flag/2` value exceeded the range accepted by OTP for that
    /// flag.
    SystemFlagValueOverflow {
        /// The flag atom name.
        flag: &'static str,
        /// The rejected value.
        value: u32,
    },
    /// A `nodes/1` filter list contained another list.
    NestedNodeFilter,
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
            Self::SystemFlagValueOverflow { flag, value } => {
                write!(
                    f,
                    "system_flag value {value} for flag {flag} exceeds i32::MAX and cannot be encoded"
                )
            }
            Self::NestedNodeFilter => {
                write!(f, "NodeFilter::Multi may not contain nested Multi variants")
            }
        }
    }
}

impl std::error::Error for ClusterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(e) => Some(e),
            Self::InvalidArgument { .. }
            | Self::CompanionRequired { .. }
            | Self::SystemFlagValueOverflow { .. }
            | Self::NestedNodeFilter => None,
        }
    }
}

// ---------------------------------------------------------------------------
// ReplyParseError
// ---------------------------------------------------------------------------

/// Errors returned when decoding an OTP reply term.
///
/// Every locally-parsed variant carries a `context: &'static str` naming
/// the call or parse site that failed, so the caller can produce useful
/// diagnostics without including full term dumps. The `NetKernel` and
/// `Global` variants instead delegate to their codec's own typed error,
/// which keeps those source diagnostics intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyParseError {
    /// The remote call returned `{badrpc, Reason}`.
    ///
    /// This is a valid RPC failure envelope, not a malformed reply. The
    /// reason is summarized to keep parse errors small while preserving the
    /// call context and failure classification.
    BadRpc {
        /// Human-readable description of the call that failed.
        context: &'static str,
        /// A lightweight description of the remote failure reason.
        reason: TermDescription,
    },
    /// The reply had a shape we did not expect (wrong arity, wrong
    /// atom key, missing field, etc.).
    UnexpectedShape {
        /// Human-readable description of what we were parsing when the
        /// unexpected shape was encountered.
        context: &'static str,
        /// A lightweight description of the term that was actually seen.
        got: TermDescription,
    },
    /// A structurally valid reply omitted a required field.
    MissingField {
        /// Human-readable description of what we were parsing when the field
        /// was found to be absent.
        context: &'static str,
        /// Name of the required field that was absent.
        field: &'static str,
    },
    /// An atom in the reply was syntactically valid but not a valid
    /// `name@host` node name.
    BadNodeName {
        /// Human-readable description of the field that failed to decode.
        context: &'static str,
        /// The raw atom text that failed `NodeName::parse`.
        name: String,
        /// The underlying node-name validation error.
        source: NodeNameError,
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
    /// here the reply was well-formed; the remote end reported a failure.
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
            Self::BadRpc { context, reason } => {
                write!(f, "remote {context} returned {{badrpc, {reason}}}")
            }
            Self::UnexpectedShape { context, got } => {
                write!(f, "unexpected reply shape in {context}: got {got}")
            }
            Self::MissingField { context, field } => {
                write!(f, "missing required field {field:?} in {context}")
            }
            Self::BadNodeName {
                context,
                name,
                source,
            } => {
                write!(f, "bad node name in {context}: {name:?}: {source}")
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
            Self::BadNodeName { source, .. } => Some(source),
            Self::NetKernel(e) => Some(e),
            Self::Global(e) => Some(e),
            Self::BadRpc { .. }
            | Self::UnexpectedShape { .. }
            | Self::MissingField { .. }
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
    use crate::deps::erly_rpc::SpawnNotNegotiated;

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
        let a = ReplyParseError::BadNodeName {
            context: "cluster:nodes",
            name: "missing-at".to_owned(),
            source: NodeNameError::BadAtCount,
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = ReplyParseError::UnexpectedShape {
            context: "cluster:shape",
            got: TermDescription::Nil,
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

/// Errors returned by [`crate::cluster::Session`] drive methods.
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
    /// The reply term matched the `{badrpc, Reason}` envelope shape.
    ///
    /// Carries the `Reason` term verbatim. Classification is by reply
    /// shape alone: the drive loop checks for the envelope before handing
    /// the reply to the parser, so any call whose successful result is
    /// itself `{badrpc, _}` (for example
    /// `rpc:call(node(), erlang, hd, [[{badrpc, badarg}]])` on pinned OTP
    /// 29.1.2) surfaces here exactly like a genuine RPC failure. Which
    /// service produced the envelope depends on the request backend
    /// (`rex` for `rpc:call`).
    BadRpc(erly_etf::Term),
    /// The RPC state machine returned `Status::Unknown` for a pending id
    /// that should still be in flight; the underlying connection was lost.
    ///
    /// `reason` carries the coarse cause, in OTP's `nodedown_reason`
    /// vocabulary, observed from the [`erly_dist::DistEvent::Closed`]
    /// event that purged the pending entry. It is `None` when the drive
    /// loop sees `Status::Unknown` without a `Closed` event in the same
    /// poll batch, which the current state-machine invariants do not
    /// produce.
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
