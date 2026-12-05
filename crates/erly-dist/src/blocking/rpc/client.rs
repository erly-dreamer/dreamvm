//! The shared blocking RPC client.

use std::marker::PhantomData;
use std::time::Duration;

use crate::blocking::{Adapter, ConnectOptions, DistConnection};
use crate::rpc::{LocalCaller, QueryCall, Rpc, RpcCall, RpcCast, RpcEnvelope};
use crate::{HandshakeIdentity, PeerInfo};
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::blocking::rpc::blocking_error::BlockingError;
use crate::blocking::rpc::drive::{DriveError, drive};

/// Error returned by the opt-in `run_rpc_*_observing_send` methods.
///
/// The wrapped error is the same per-crate error value that [`run_rpc`]
/// would return. `request_sent` tells the caller whether the initial RPC
/// request must be assumed to have reached the adapter before the failure
/// surfaced, which is the decision point for any best-effort remote cleanup.
///
/// [`run_rpc`]: BlockingClient::run_rpc
#[derive(Debug)]
pub struct RunRpcError<E> {
    error: E,
    request_sent: bool,
}

impl<E> RunRpcError<E> {
    fn before_send(error: E) -> Self {
        Self {
            error,
            request_sent: false,
        }
    }

    fn after_send(error: E) -> Self {
        Self {
            error,
            request_sent: true,
        }
    }

    /// Whether the initial RPC request must be assumed to have been accepted
    /// by the adapter before this error occurred.
    ///
    /// Only a failure produced before the client offered the message to the
    /// adapter (the once-closed short-circuit) guarantees rejection. An error
    /// returned by `adapter.send` itself does not: the shared blocking driver
    /// commits the encoded request to its output buffer before a best-effort
    /// flush, so a write error can surface while the adapter still holds the
    /// request. Custody is therefore reported as sent on any adapter send
    /// failure, letting cleanup consumers attempt their best-effort stop
    /// whenever the remote may have seen the request.
    pub fn request_sent(&self) -> bool {
        self.request_sent
    }

    /// Consume the wrapper and return the original per-crate error.
    pub fn into_error(self) -> E {
        self.error
    }

    /// Borrow the original per-crate error.
    pub fn error(&self) -> &E {
        &self.error
    }
}

/// The default per-call RPC round-trip deadline (5s) a freshly-built
/// [`BlockingClient`] uses until [`BlockingClient::set_rpc_timeout`] overrides it.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// The blocking RPC client embedding hosts compose.
///
/// Holds the dist-control-plane adapter, the [`Rpc`] correlation state
/// machine, the validated peer identity, and the per-call timeout, and
/// drives one request/reply round-trip per [`BlockingClient::run_rpc`]
/// call. A host composes this as
/// `XClient<A>(BlockingClient<A, XClientError>)`, delegating the lifecycle
/// methods and calling `run_rpc` from each typed query method.
///
/// Generic over the adapter `A` so tests can substitute a recording mock,
/// and over the caller's error type `E` (which implements [`BlockingError`]
/// so this base can build the `Connect` / `Adapter` / `RpcTimeout` /
/// `NodeDown` variants).
pub struct BlockingClient<A: Adapter, E: BlockingError> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
    // `E` is used only to build error values in `connect` / `run_rpc`; it is
    // never stored. `fn() -> E` keeps the marker from imposing Send/Sync
    // bounds on `E`.
    _marker: PhantomData<fn() -> E>,
}

/// Type alias for [`BlockingClient`].
pub type BlockingRpcClient<A, E> = BlockingClient<A, E>;

impl<E: BlockingError> BlockingClient<DistConnection, E> {
    /// Connect to a remote BEAM node and prepare for RPC.
    ///
    /// Validates the local caller identity first (`LocalCaller::try_from`,
    /// rejecting a zero creation via `E::from_zero_creation` before any
    /// network round-trip), then performs the full EPMD lookup + dist
    /// handshake via [`crate::blocking::connect`] and synthesises the
    /// [`Rpc`] state machine from the validated identity and the
    /// post-handshake negotiated flags.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, E> {
        // Guard creation==0 before the network round-trip: the identity
        // is caller-supplied, the check is local, and the dist handshake
        // would otherwise burn an EPMD lookup + TCP connect on every
        // invalid identity. Matches the early-guard pattern in
        // a cluster client's connect path.
        let lc = LocalCaller::try_from(local).map_err(E::from_zero_creation)?;
        let conn =
            crate::blocking::connect(local, peer, cookie, options).map_err(E::from_connect)?;
        let peer_info = conn.peer().clone();
        // Read the post-handshake negotiated flag set so the `Rpc` state
        // machine knows whether the peer supports erpc (DFLAG_SPAWN). Without
        // this, every `erpc_call*` / `erpc_cast` through the convenience
        // `connect` path would return `Err(SpawnNotNegotiated)` even when the
        // peer announced support during the handshake. Mirrors the pattern in
        // the tokio pool's constructor for consistency.
        let spawn_negotiated = conn.negotiated_flags().contains(crate::DFlag::Spawn);
        Ok(Self::with_adapter(
            conn,
            Rpc::new(lc, spawn_negotiated),
            peer_info,
        ))
    }
}

impl<A: Adapter, E: BlockingError> BlockingClient<A, E> {
    /// Build a `BlockingClient` from caller-supplied parts.
    ///
    /// The composition point for non-default adapters: a wrapper's
    /// `with_adapter` (recording mock) and any node-bound constructor
    /// builds the adapter + [`Rpc`] themselves, then hands them here.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            _marker: PhantomData,
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The per-call RPC timeout: a reply-wait budget checked between driver
    /// steps, not a whole-operation deadline. It does not cover the initial
    /// send, and no individual adapter send is capped by it. Defaults to
    /// [`DEFAULT_RPC_TIMEOUT`].
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout. Applies to every subsequent
    /// [`BlockingClient::run_rpc`] (but not calls that pass their own timeout
    /// via [`BlockingClient::run_rpc_with_timeout`]).
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// Set the default group leader the [`Rpc`] state machine attributes to
    /// calls (forwards to [`Rpc::set_default_gleader`]).
    ///
    /// Callers whose remote calls produce IO (for example the profilers
    /// `eprof` / `fprof`, which bootstrap the peer-side `user` pid here
    /// after connecting so profiler output is routed correctly) set this
    /// once before issuing queries.
    pub fn set_default_gleader(&mut self, gleader: Option<Pid>) {
        self.rpc.set_default_gleader(gleader);
    }

    /// Explicit close. Equivalent to dropping the client; surfaced for symmetry
    /// with `crate::blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    /// Drive one RPC round-trip with the client's configured
    /// [`BlockingClient::rpc_timeout`]. Returns the raw reply
    /// [`Term`]; the caller decodes it into a typed value.
    pub fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, E> {
        self.run_rpc_observing_send(env)
            .map_err(RunRpcError::into_error)
    }

    /// Drive a typed [`RpcCall`] round-trip with the client's configured
    /// [`BlockingClient::rpc_timeout`] and decode its reply.
    pub fn call<C>(&mut self, call: C) -> Result<C::Output, E>
    where
        C: RpcCall,
        E: From<C::Error>,
    {
        let env = call.into_envelope();
        let label = env.label;
        let reply = self.run_rpc(env)?;
        C::decode_reply(reply, label).map_err(E::from)
    }

    /// Drive a typed [`RpcCall`] round-trip with an explicit per-call `timeout`
    /// and decode its reply.
    pub fn call_with_timeout<C>(&mut self, call: C, timeout: Duration) -> Result<C::Output, E>
    where
        C: RpcCall,
        E: From<C::Error>,
    {
        let env = call.into_envelope();
        let label = env.label;
        let reply = self.run_rpc_with_timeout(env, timeout)?;
        C::decode_reply(reply, label).map_err(E::from)
    }

    /// Drive a borrowed stateless [`QueryCall`] round-trip with the client's
    /// configured [`BlockingClient::rpc_timeout`] and decode its reply.
    pub fn call_query<C>(&mut self, query: &C) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query_with_timeout(query, self.rpc_timeout)
    }

    /// Drive a borrowed stateless [`QueryCall`] round-trip with an explicit
    /// per-call `timeout` and decode its reply.
    pub fn call_query_with_timeout<C>(
        &mut self,
        query: &C,
        timeout: Duration,
    ) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        let env = query.encode().into_wire_envelope(query.label());
        let reply = self.run_rpc_with_timeout(env, timeout)?;
        C::decode(reply).map_err(E::from)
    }

    /// Alias for [`BlockingClient::call_query`].
    pub fn call_stateless<C>(&mut self, query: &C) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query(query)
    }

    /// Alias for [`BlockingClient::call_query_with_timeout`].
    pub fn call_stateless_with_timeout<C>(
        &mut self,
        query: &C,
        timeout: Duration,
    ) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query_with_timeout(query, timeout)
    }

    /// Send a fire-and-forget legacy `rpc:cast` over the underlying adapter.
    pub fn cast<C: RpcCast>(&mut self, cast: C) -> Result<(), E> {
        let env = cast.into_envelope();
        if self.rpc.close_reason().is_some() {
            return Err(E::from_node_down(env.label));
        }
        let msg = self.rpc.cast(env.module, env.function, env.args);
        self.adapter
            .send(msg)
            .map_err(|e| E::from_adapter(Box::new(e)))
    }

    /// Drive one RPC round-trip with an explicit per-call `timeout`,
    /// overriding the client default. For calls whose reply deadline
    /// is intrinsic to the operation (a `timer:sleep` leg, a long
    /// `analyze`) rather than the caller's general preference.
    ///
    /// The timeout budgets the reply drive and starts after the request has
    /// been handed to the adapter; it does not cover request construction,
    /// the initial send, or any adapter callback work.
    pub fn run_rpc_with_timeout(&mut self, env: RpcEnvelope, timeout: Duration) -> Result<Term, E> {
        self.run_rpc_with_timeout_observing_send(env, timeout)
            .map_err(RunRpcError::into_error)
    }

    /// Drive one RPC round-trip with the client's configured
    /// [`rpc_timeout`](BlockingClient::rpc_timeout), returning an error
    /// wrapper that records whether the initial request was sent.
    ///
    /// Most callers should use [`BlockingClient::run_rpc`]. Callers that
    /// may need to clean up remote state after a partially completed
    /// setup use this method to distinguish a local send failure (the
    /// request never reached the adapter) from failures that occurred
    /// after the request was sent (timeout, node-down, mid-call adapter
    /// error).
    pub fn run_rpc_observing_send(&mut self, env: RpcEnvelope) -> Result<Term, RunRpcError<E>> {
        self.run_rpc_with_timeout_observing_send(env, self.rpc_timeout)
    }

    /// Drive one RPC round-trip with an explicit per-call `timeout`,
    /// returning an error wrapper that records whether the initial request
    /// was sent.
    pub fn run_rpc_with_timeout_observing_send(
        &mut self,
        env: RpcEnvelope,
        timeout: Duration,
    ) -> Result<Term, RunRpcError<E>> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        // Short-circuit on a once-closed connection so post-NodeDown calls
        // surface the same `NodeDown` shape as the call that first observed
        // the close. Without this, the adapter's `send` returns its own
        // closed error and the caller would see `Adapter(_)` for every
        // call after the first.
        if self.rpc.close_reason().is_some() {
            return Err(RunRpcError::before_send(E::from_node_down(label)));
        }
        let (pending_id, msg) = self.rpc.call(module, function, args);
        if let Err(e) = self.adapter.send(msg) {
            // `rpc.call` inserted a pending entry (into `pending` +
            // `alias_index`); a failed send would otherwise orphan it. Cancel
            // it -- matching the timeout path's cleanup -- so it neither leaks
            // nor lets a late reply that races the failure resurrect the call.
            //
            // The transport error itself is preserved as the typed `Adapter`
            // variant rather than collapsed into a bare `NodeDown`: that is
            // the established workspace contract (every `-blocking` client's
            // reply-unwrapping tests pin it) and the resilience discipline's
            // preference for surfacing the typed source over flattening it.
            // A caller driving reconnection matches `Adapter` (which carries
            // the broken-pipe / reset cause) alongside `NodeDown`. Distinct
            // from the once-closed short-circuit above, which has already
            // observed `NodeDown` and has no fresh transport error to report.
            //
            // Custody is reported as sent (`after_send`): the shared blocking
            // driver commits the encoded request to its output buffer before
            // a best-effort flush, so a send error does not prove the request
            // was rejected before admission. Cleanup consumers must be able
            // to assume the remote may have seen the message.
            self.rpc.cancel(pending_id);
            return Err(RunRpcError::after_send(E::from_adapter(Box::new(e))));
        }
        drive(&mut self.adapter, &mut self.rpc, pending_id, timeout).map_err(|e| match e {
            DriveError::Timeout => RunRpcError::after_send(E::from_rpc_timeout(label)),
            DriveError::NodeDown => RunRpcError::after_send(E::from_node_down(label)),
            DriveError::Adapter(e) => RunRpcError::after_send(E::from_adapter(Box::new(e))),
        })
    }
}
