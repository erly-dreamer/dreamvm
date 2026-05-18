//! Error type for the live tracer.

use std::io;

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_rpc::SpawnNotNegotiated;
use rizer_tracer_client::TracerError;

/// Errors returned by [`TraceLive`](crate::TraceLive) and
/// [`TraceSession`](crate::TraceSession).
#[derive(Debug, thiserror::Error)]
pub enum TraceLiveError {
    /// Connect / dist-handshake failure during [`TraceLive::connect`].
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),
    /// Mid-session control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::Adapter
    /// [`DistConnection`]: rizer_erldist_blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),
    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed (e.g. `dbg:tracer`).
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay
        /// small (the [`Term`] graph can be arbitrarily large).
        term: Box<Term>,
    },
    /// Remote `dbg:tp` / `dbg:p` / `dbg:tracer` returned `{error, _}`.
    #[error("remote refused {call}: {reason:?}")]
    RemoteRefused {
        /// The remote function that refused (e.g. `dbg:tracer`).
        call: &'static str,
        /// The `Reason` term from the `{error, Reason}` reply.
        /// Boxed so error variants stay small.
        reason: Box<Term>,
    },
    /// Tracer-port TCP setup failed (could not connect to the listen
    /// port the remote node reported).
    #[error("could not connect to tracer port: {0}")]
    TracerListen(#[source] io::Error),
    /// Transport on the trace stream.
    #[error("trace stream failed: {0}")]
    TraceStream(#[source] TracerError),
    /// Caller supplied a recipe we cannot serialise (e.g. a
    /// `Pattern::Raw` with a non-list body, or an invariant-violating
    /// `Limits` configuration).
    #[error("invalid recipe: {0}")]
    InvalidRecipe(&'static str),
    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted (ADR 0012).
    #[error("rpc encode failed: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),
    /// The remote node closed the dist connection or the alias-reply
    /// was never seen, so the RPC can no longer be matched.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },
    /// `Rpc::poll` returned `Status::Unknown` mid-session, indicating
    /// the dist channel went down between sending and receiving.
    #[error("dist channel went down before {call} completed")]
    NodeDown {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },
}

impl From<SpawnNotNegotiated> for TraceLiveError {
    fn from(e: SpawnNotNegotiated) -> Self {
        TraceLiveError::SpawnNotNegotiated(e)
    }
}
