//! Error type for the blocking process-info wrapper.
//!
//! Wraps `erly_process_info::ProcessInfoError` (the sans-io codec
//! error) and adds the blocking-tier failure modes the codec cannot
//! express: the drive-loop modes `Connect`, `Adapter`, `RpcTimeout`,
//! and `NodeDown`, plus the identity-validation mode `ZeroCreation`
//! (caller `creation == 0`, ADR 0012). Per ADR 0017's
//! API-stability commitment, the variant set is the same as the
//! pre-split `ProcessInfoClientError`; `From<ProcessInfoError>`
//! flattens decoder errors into the matching variants so call sites
//! can `?`-propagate without explicit conversion.

use std::error::Error as StdError;

use erly_erldist_blocking::DistBlockingError;
use erly_etf::Term;
use erly_process_info::{Item, ProcessInfoError};

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// ProcessInfoClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`ProcessInfoClient`](crate::ProcessInfoClient).
#[derive(Debug, thiserror::Error)]
pub enum ProcessInfoClientError {
    /// Connect / dist-handshake failure during
    /// [`ProcessInfoClient::connect`](crate::ProcessInfoClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_process_info::ProcessInfoError::BadRpc`; see that
    /// type for the full OTP source reference.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (a top-level shape that is neither
    /// `undefined` nor a list, or a non-pid in the `processes/0` reply).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-item decoder rejected the value -- the proplist arrived but a
    /// specific item's value did not match its declared shape.
    #[error("decode failed for item {item:?} in {call}: {got}")]
    DecodeItem {
        /// The remote call whose reply contained the bad item.
        call: &'static str,
        /// The item whose value was malformed.
        item: Item,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed")]
    NodeDown {
        /// The remote call we were waiting for.
        call: &'static str,
    },
    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: erly_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(erly_rpc::ZeroCreation),
}

impl From<ProcessInfoError> for ProcessInfoClientError {
    fn from(e: ProcessInfoError) -> Self {
        match e {
            ProcessInfoError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            ProcessInfoError::UnexpectedReply { call, term } => {
                Self::UnexpectedReply { call, term }
            }
            ProcessInfoError::DecodeItem { call, item, got } => {
                Self::DecodeItem { call, item, got }
            }
        }
    }
}

impl erly_rpc_blocking::BlockingError for ProcessInfoClientError {
    fn from_connect(err: DistBlockingError) -> Self {
        Self::Connect(err)
    }
    fn from_adapter(err: Box<dyn StdError + Send + Sync>) -> Self {
        Self::Adapter(err)
    }
    fn from_rpc_timeout(call: &'static str) -> Self {
        Self::RpcTimeout { call }
    }
    fn from_node_down(call: &'static str) -> Self {
        Self::NodeDown { call }
    }
    fn from_zero_creation(source: erly_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}
