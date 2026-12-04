//! `SystemInfoClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::system_info::{
    MemorySnapshot, MemoryType, NodeFilter, NodeInfo, NodesInfoOptions, StatisticsKey,
    StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey, SystemInfoValue,
    apply_system_info_value, encode_memory_call, encode_memory_one_call, encode_nodes_call,
    encode_nodes_filtered_call, encode_nodes_with_info_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call, parse_memory_one_reply, parse_memory_reply,
    parse_nodes_reply, parse_nodes_with_info_reply, parse_statistics_reply,
    parse_system_flag_reply, parse_system_info_reply,
};
use erly_symbols::NodeName;

use crate::system_info::blocking::error::SystemInfoClientError;

/// A live connection to a remote BEAM node for querying VM-wide information.
///
/// Wraps `erlang:system_info/1`, `erlang:system_flag/2`,
/// `erlang:statistics/1`, `erlang:memory/0,1`, and `erlang:nodes/0,1,2`
/// via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed system-info query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`SystemInfoClient::connect`].
pub struct SystemInfoClient<A: Adapter = DistConnection>(BlockingClient<A, SystemInfoClientError>);

impl SystemInfoClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for system-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SystemInfoClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> SystemInfoClient<A> {
    /// Build a `SystemInfoClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`SystemInfoClient::connect`] when the
    /// caller already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple, so several client constructors can chain on
    /// a single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SystemInfoClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `SystemInfoClient` drop;
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- system_info -----

    /// Query `erlang:system_info(Key)` for a single key.
    ///
    /// Each key requires one round trip; the BIF takes a single atom per call.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
    pub fn system_info(
        &mut self,
        key: SystemInfoKey,
    ) -> Result<SystemInfoValue, SystemInfoClientError> {
        let reply = self.0.run_rpc(encode_system_info_call(key.clone()))?;
        parse_system_info_reply(reply, key, "erlang:system_info").map_err(Into::into)
    }

    /// Query `erlang:system_info/1` for multiple keys, assembling a [`SystemInfo`].
    ///
    /// **N round trips**: the BIF takes one key per call; this wrapper loops on
    /// the local side. N keys = N round trips. Callers wanting batched fetches
    /// accept the per-call cost. A single decode error short-circuits and returns
    /// immediately; the connection remains usable.
    ///
    /// Keys with no aggregate projection -- opaque-term keys such as
    /// `cpu_topology`, and the parameterized `{wordsize, internal |
    /// external}` variants -- are rejected with
    /// [`SystemInfoClientError::NoAggregateProjection`] once their reply
    /// decodes: this wrapper would otherwise discard the decoded value.
    /// Fetch those keys with `system_info(key)` directly.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
    pub fn system_info_many(
        &mut self,
        keys: &[SystemInfoKey],
    ) -> Result<SystemInfo, SystemInfoClientError> {
        let mut info = SystemInfo::default();
        for key in keys {
            let val = self.system_info(key.clone())?;
            let before = info.clone();
            apply_system_info_value(&mut info, key, val);
            if info == before {
                return Err(SystemInfoClientError::NoAggregateProjection { key: key.clone() });
            }
        }
        Ok(info)
    }

    // ----- statistics -----

    /// Query `erlang:statistics(Key)` for a single key.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::statistics/1`, lines 9372-9432.
    pub fn statistics(
        &mut self,
        key: StatisticsKey,
    ) -> Result<StatisticsValue, SystemInfoClientError> {
        let reply = self.0.run_rpc(encode_statistics_call(key))?;
        parse_statistics_reply(reply, key, "erlang:statistics").map_err(Into::into)
    }

    // ----- memory -----

    /// Query `erlang:memory()` -- full snapshot of all memory categories.
    ///
    /// Returns a [`MemorySnapshot`] with `Option<u64>` per category.
    /// Unknown categories from newer OTP releases are silently ignored.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/0`, lines 13018-13035.
    pub fn memory(&mut self) -> Result<MemorySnapshot, SystemInfoClientError> {
        let reply = self.0.run_rpc(encode_memory_call())?;
        parse_memory_reply(reply, "erlang:memory").map_err(Into::into)
    }

    /// Query `erlang:memory(Type)` for a single memory category.
    ///
    /// Returns a `u64` byte count for the requested type.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/1`, lines 13062-13099.
    pub fn memory_one(&mut self, ty: MemoryType) -> Result<u64, SystemInfoClientError> {
        let reply = self.0.run_rpc(encode_memory_one_call(ty))?;
        parse_memory_one_reply(reply, ty, "erlang:memory").map_err(Into::into)
    }

    // ----- nodes -----

    /// Query `erlang:nodes()` -- visible connected nodes.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/0`, lines 11530-11639.
    pub fn nodes(&mut self) -> Result<Vec<NodeName>, SystemInfoClientError> {
        let reply = self.0.run_rpc(encode_nodes_call())?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filter)` -- filtered node list.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/1`, lines 11530-11639.
    pub fn nodes_filtered(
        &mut self,
        filter: NodeFilter,
    ) -> Result<Vec<NodeName>, SystemInfoClientError> {
        let envelope = encode_nodes_filtered_call(&filter).map_err(SystemInfoClientError::from)?;
        let reply = self.0.run_rpc(envelope)?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filters, Options)` -- filtered node list with per-node info.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11625-11639.
    pub fn nodes_with_info(
        &mut self,
        filter: NodeFilter,
        opts: NodesInfoOptions,
    ) -> Result<Vec<NodeInfo>, SystemInfoClientError> {
        let envelope =
            encode_nodes_with_info_call(&filter, &opts).map_err(SystemInfoClientError::from)?;
        let reply = self.0.run_rpc(envelope)?;
        parse_nodes_with_info_reply(reply, &filter, &opts, "erlang:nodes").map_err(Into::into)
    }

    /// Lazy iterator over `erlang:nodes(Filters, Options)` results.
    ///
    /// Semantically equivalent to [`nodes_with_info`] but returns
    /// `impl Iterator<Item = Result<NodeInfo, SystemInfoClientError>>`
    /// instead of `Result<Vec<NodeInfo>, ...>`.
    ///
    /// **The RPC reply itself is monolithic; this iterator wraps eager
    /// parsing. The benefit is API ergonomics, not wire-level streaming.**
    /// The full RPC round trip and decode occur before the first item is
    /// yielded. A cluster-topology tool walking the results does not need
    /// to materialise the Vec in its own code; it can drive the iterator
    /// directly and short-circuit on the first error.
    ///
    /// ## Error policy
    ///
    /// - **RPC-level failures** (encode error, transport failure, timeout,
    ///   node down, bad-RPC envelope, unexpected top-level reply shape):
    ///   a single `Err` item is yielded and the iterator ends. These are
    ///   whole-reply failures; there is no partial result to surface.
    /// - **Per-node decode errors**: `erlang:nodes/2` returns all node
    ///   entries in one list. The underlying codec either decodes the
    ///   entire list successfully or returns one error for the first
    ///   malformed entry; there is no partial-success wire shape.
    ///   A decode error therefore also surfaces as a single `Err` item.
    ///
    /// Callers that want all-or-nothing semantics can
    /// `.collect::<Result<Vec<_>, _>>()`.
    ///
    /// [`nodes_with_info`]: SystemInfoClient::nodes_with_info
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11625-11639.
    pub fn nodes_with_info_iter(
        &mut self,
        filter: NodeFilter,
        opts: NodesInfoOptions,
    ) -> NodesWithInfoIter {
        match self.nodes_with_info(filter, opts) {
            Ok(vec) => NodesWithInfoIter::ok(vec),
            Err(e) => NodesWithInfoIter::err(e),
        }
    }

    // ----- system_flag -----

    /// Set a VM-wide flag and return its previous value.
    ///
    /// Only the typed [`SystemFlag`] variants are exposed. The BIF
    /// returns the previous flag value directly (not wrapped in
    /// `{ok, ...}`).
    ///
    /// The flag operation runs inside the transient worker process the
    /// peer's `rpc` machinery spawns for the call (`rpc.erl`
    /// `do_call`), not inside a caller-owned process. That worker exits
    /// right after replying, so flags whose semantics are tied to the
    /// calling process are scoped to the call: a
    /// [`SystemFlag::MultiScheduling`] block is released and
    /// `SystemFlag::SchedulerWallTime` accounting stops when the worker
    /// dies. Keep a long-lived peer-side owner process for flags that
    /// must outlive the call.
    ///
    /// Heap policy maps use [`crate::system_info::MaxHeapSizeOptions`].
    /// Omitted booleans preserve their current defaults, and the previous
    /// policy is returned as a normalized
    /// [`crate::system_info::MaxHeapSizeSettings`] value.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`, lines 9912-9975.
    pub fn system_flag(
        &mut self,
        flag: SystemFlag,
    ) -> Result<SystemFlagPrevious, SystemInfoClientError> {
        let env = encode_system_flag_call(&flag).map_err(SystemInfoClientError::from)?;
        let reply = self.0.run_rpc(env)?;
        parse_system_flag_reply(reply, &flag, "erlang:system_flag").map_err(Into::into)
    }

    // ----- convenience -----

    /// Equivalent to `system_info(SchedulersOnline)` with the integer cast to `u32`.
    ///
    /// One round trip. Sugar over the typed `system_info` call.
    pub fn schedulers_online(&mut self) -> Result<u32, SystemInfoClientError> {
        let val = self.system_info(SystemInfoKey::SchedulersOnline)?;
        match val {
            SystemInfoValue::UnsignedInteger(n) => {
                u32::try_from(n).map_err(|_| SystemInfoClientError::DecodeKey {
                    call: "erlang:system_info",
                    key: crate::system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                    // Never render a wrong-sign value: magnitudes above
                    // `i64::MAX` fall to `OtherShape` (see `describe_u64`).
                    got: super::super::describe_u64(n),
                })
            }
            _other => Err(SystemInfoClientError::DecodeKey {
                call: "erlang:system_info",
                key: crate::system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                // OTP's `system_info(schedulers_online)` always returns an
                // integer; any non-`UnsignedInteger` shape is structurally
                // unexpected. We surface `OtherShape` rather than fabricate
                // a typed TermDescription from the SystemInfoValue debug repr
                // (which would lie about an atom shape via
                // `TermDescription::Atom`). A future audit can widen
                // TermDescription with a `Diagnostic(String)` variant if
                // richer information is needed at this boundary.
                got: crate::system_info::TermDescription::OtherShape,
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// NodesWithInfoIter
// ---------------------------------------------------------------------------

/// Iterator returned by [`SystemInfoClient::nodes_with_info_iter`].
///
/// Wraps the eagerly-parsed result of `erlang:nodes/2`. Both the RPC round
/// trip and the full decode complete before the first `next()` call; the
/// iterator then yields items from the in-memory `Vec<NodeInfo>`.
///
/// See [`SystemInfoClient::nodes_with_info_iter`] for the error policy.
#[derive(Debug)]
pub struct NodesWithInfoIter {
    inner: NodesWithInfoInner,
}

#[derive(Debug)]
enum NodesWithInfoInner {
    Ok(std::vec::IntoIter<NodeInfo>),
    Err(Option<SystemInfoClientError>),
}

impl NodesWithInfoIter {
    fn ok(vec: Vec<NodeInfo>) -> Self {
        Self {
            inner: NodesWithInfoInner::Ok(vec.into_iter()),
        }
    }

    fn err(e: SystemInfoClientError) -> Self {
        Self {
            inner: NodesWithInfoInner::Err(Some(e)),
        }
    }
}

impl Iterator for NodesWithInfoIter {
    type Item = Result<NodeInfo, SystemInfoClientError>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            NodesWithInfoInner::Ok(iter) => iter.next().map(Ok),
            NodesWithInfoInner::Err(slot) => slot.take().map(Err),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.inner {
            NodesWithInfoInner::Ok(iter) => iter.size_hint(),
            NodesWithInfoInner::Err(slot) => {
                let n = usize::from(slot.is_some());
                (n, Some(n))
            }
        }
    }
}
