//! `NetKernelClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, DFlag, DFlags, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::net_kernel::{
    AllowOutcome, AllowedNodes, InetOpt, NetTicktimeChange, NodenameOutcome, Pid, SetoptsOutcome,
    encode_allow_call, encode_allowed_call, encode_dflag_unicode_io_call,
    encode_get_net_ticktime_call, encode_get_state_call, encode_nodename_call,
    encode_set_net_ticktime_call, encode_setopts_call, parse_allow_reply, parse_allowed_reply,
    parse_dflag_unicode_io_reply, parse_get_net_ticktime_reply, parse_get_state_reply,
    parse_nodename_reply, parse_set_net_ticktime_reply, parse_setopts_reply,
};
use erly_symbols::{Atom, NodeName};

use crate::net_kernel::tokio::error::NetKernelClientError;

pub(crate) use crate::net_kernel::{DistState, NetTicktime};

/// An async connection to a remote BEAM node for querying and mutating
/// `net_kernel` state.
///
/// Wraps `net_kernel:nodename/0`, `net_kernel:get_state/0`,
/// `net_kernel:get_net_ticktime/0`, `net_kernel:allowed/0` (queries),
/// and `net_kernel:set_net_ticktime/1,2`, `net_kernel:allow/1`
/// (mutations) via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `net_kernel` query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`NetKernelClient::connect`].
pub struct NetKernelClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, NetKernelClientError>,
    PeerInfo,
);

fn rpc_from_negotiated_flags(local: LocalCaller, flags: DFlags) -> Rpc {
    Rpc::new(local, flags.contains(DFlag::Spawn))
}

impl NetKernelClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `net_kernel` queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, NetKernelClientError> {
        // Validate the local caller identity before any network I/O so a
        // zero-creation identity fails typed and local, matching the other
        // tokio clients in this crate.
        let lc = LocalCaller::try_from(local).map_err(NetKernelClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(NetKernelClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = rpc_from_negotiated_flags(lc, conn.negotiated_flags());
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> NetKernelClient<A> {
    /// Build a `NetKernelClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`NetKernelClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`NetKernelClientError::RpcTimeout`]).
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
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    // ----- nodename -----

    /// Query `net_kernel:nodename/0`.
    ///
    /// Returns the atom node name of the remote peer (e.g. `'peer@host'`)
    /// as [`NodenameOutcome::Named`], or [`NodenameOutcome::Ignored`]
    /// when the `net_kernel` gen_server is unavailable on the remote peer
    /// (the `ignored` sentinel from `retry_request_maybe/1`).
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::nodename/0` line 282;
    /// `handle_call(nodename, ...)` lines 1242-1243;
    /// `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771.
    pub async fn nodename(&self) -> Result<NodenameOutcome, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_nodename_call()).await?;
        parse_nodename_reply(reply, "net_kernel:nodename").map_err(Into::into)
    }

    // ----- get_state -----

    /// Query `net_kernel:get_state/0`.
    ///
    /// Returns a [`DistState`] describing how distribution is running on
    /// the remote node. Available on OTP 25.0+ peers.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
    /// spec lines 324-327.
    pub async fn get_state(&self) -> Result<DistState, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_get_state_call()).await?;
        parse_get_state_reply(reply, "net_kernel:get_state").map_err(Into::into)
    }

    // ----- get_net_ticktime -----

    /// Query `net_kernel:get_net_ticktime/0`.
    ///
    /// Returns the current net tick time in seconds, whether a tick time
    /// change is in progress, or [`NetTicktime::Ignored`] if distribution
    /// is not running on the peer.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
    /// lines 465-466; spec lines 462-464.
    pub async fn get_net_ticktime(&self) -> Result<NetTicktime, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_get_net_ticktime_call()).await?;
        parse_get_net_ticktime_reply(reply, "net_kernel:get_net_ticktime").map_err(Into::into)
    }

    // ----- allowed -----

    /// Query `net_kernel:allowed/0`.
    ///
    /// Returns the list of explicitly allowed nodes:
    /// - [`AllowedNodes::Open`] -- no restriction (`{ok, []}`); any node
    ///   with the matching cookie may connect.
    /// - [`AllowedNodes::Restricted`] -- explicit allow-list (`{ok, [node(), ...]}`).
    /// - [`AllowedNodes::Ignored`] -- the `net_kernel` gen_server was
    ///   unavailable; the bare atom `ignored` was returned via
    ///   `retry_request_maybe/1`.
    ///
    /// Available since OTP 26.0 (exported; documented since OTP 28.0).
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::allowed/0` line 276;
    /// spec lines 274-275; `handle_call(allowed, ...)` lines 1222-1223.
    pub async fn allowed(&self) -> Result<AllowedNodes, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_allowed_call()).await?;
        parse_allowed_reply(reply, "net_kernel:allowed").map_err(Into::into)
    }

    // ----- dflag_unicode_io -----

    /// Query `net_kernel:dflag_unicode_io/1`.
    ///
    /// `pid` is the pid whose originating node's connection is inspected.
    /// Returns `true` when the peer's dist entry for that pid's node
    /// negotiated `DFLAG_UNICODE_IO` (or when the pid is local to the
    /// peer), `false` otherwise. The BIF is C-implemented
    /// (`erts/emulator/beam/dist.c` lines 6669-6685); unlike the
    /// gen_server-backed queries in this family, `dflag_unicode_io/1`
    /// does not return the bare atom `ignored`.
    ///
    /// A non-pid argument raises `badarg` on the peer; over RPC that
    /// surfaces as `BadRpc { reason: {'EXIT', badarg} }`.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1`
    /// spec line 233; C BIF in `erts/emulator/beam/dist.c` lines
    /// 6669-6685; `DFLAG_UNICODE_IO` defined in
    /// `erts/emulator/beam/dist.h` line 42.
    pub async fn dflag_unicode_io(&self, pid: Pid) -> Result<bool, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_dflag_unicode_io_call(pid)).await?;
        parse_dflag_unicode_io_reply(reply, "net_kernel:dflag_unicode_io").map_err(Into::into)
    }

    // ----- set_net_ticktime -----

    /// Call `net_kernel:set_net_ticktime/2`.
    ///
    /// `seconds` is the new net tick time; `transition_period` is the
    /// transition window in seconds (pass `60` for `set_net_ticktime/1`
    /// semantics -- OTP's `?DEFAULT_TRANSITION_PERIOD`).
    ///
    /// Returns [`NetTicktimeChange::Unchanged`] when `seconds` already
    /// matches the current tick time, [`NetTicktimeChange::ChangeInitiated`]
    /// when a transition has begun, [`NetTicktimeChange::OngoingChangeTo`]
    /// when a change was already in progress (the reply carries the
    /// in-progress target, not the newly requested value -- OTP discards
    /// the new request), or [`NetTicktimeChange::Ignored`] if distribution
    /// is not running on the peer.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::set_net_ticktime/1,2`
    /// lines 434-445; spec lines 427-433, 438-443;
    /// `handle_call({new_ticktime,...})` lines 1261-1312.
    pub async fn set_net_ticktime(
        &self,
        seconds: u64,
        transition_period: u64,
    ) -> Result<NetTicktimeChange, NetKernelClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_net_ticktime_call(seconds, transition_period))
            .await?;
        parse_set_net_ticktime_reply(reply, "net_kernel:set_net_ticktime").map_err(Into::into)
    }

    // ----- allow -----

    /// Call `net_kernel:allow/1`.
    ///
    /// `nodes` is the list of node-name atoms to add to the peer's
    /// allow-list. Passing an empty list is a documented no-op on the OTP
    /// side and is the safe way to observe the `ok` reply shape without
    /// mutating the peer's allow-list.
    ///
    /// **One-way mutation.** Once the allow-list is non-empty, OTP does not
    /// support removing nodes from it; any node not in the list will be
    /// rejected on future connection attempts to the peer. Callers should
    /// treat a non-empty `nodes` argument as a permanent restriction for
    /// the peer's lifetime.
    ///
    /// Returns [`AllowOutcome::Allowed`] (`ok`; all elements were atoms),
    /// [`AllowOutcome::Rejected`] (`error`; at least one element was not an
    /// atom), or [`AllowOutcome::Ignored`] (gen_server unavailable).
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::allow/1` line 266;
    /// spec lines 264-265; `handle_call({allow, Nodes}, ...)` lines
    /// 1212-1220.
    pub async fn allow(&self, nodes: Vec<Atom>) -> Result<AllowOutcome, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_allow_call(nodes)).await?;
        parse_allow_reply(reply, "net_kernel:allow").map_err(Into::into)
    }

    // ----- setopts -----

    /// Call `net_kernel:setopts/2`.
    ///
    /// `node` is the target: a connected node-name atom, or the atom `new`
    /// (`Atom::known("new")`) to apply the options to the distribution
    /// sockets of all *future* connected nodes (also adding them to the
    /// peer's `inet_dist_listen_options` / `inet_dist_connect_options`
    /// kernel config). `opts` is the typed inet-option list ([`InetOpt`]).
    ///
    /// Returns [`SetoptsOutcome::Ok`] when the options were applied,
    /// [`SetoptsOutcome::Error`] carrying the `Reason` atom (an
    /// `inet:posix()` code, `noconnection` when `node` was not connected, or
    /// `enotsup`), or [`SetoptsOutcome::Ignored`] when the local node on the
    /// peer side is not alive.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::setopts/2` lines
    /// 3001-3007; spec lines 3001-3004; `handle_call({setopts, ...}, ...)`
    /// lines 1312-1316.
    pub async fn setopts(
        &self,
        node: Atom,
        opts: &[InetOpt],
    ) -> Result<SetoptsOutcome, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_setopts_call(node, opts)).await?;
        parse_setopts_reply(reply, "net_kernel:setopts").map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use erly_etf::Term;

    use super::*;

    fn local_caller() -> LocalCaller {
        LocalCaller::new(
            NodeName::parse("client@localhost").expect("valid node name"),
            NonZeroU32::new(1).expect("non-zero creation"),
        )
    }

    #[test]
    fn negotiated_spawn_flag_enables_erpc() {
        let mut rpc =
            rpc_from_negotiated_flags(local_caller(), DFlags::default().set(DFlag::Spawn));

        assert!(
            rpc.erpc_cast(
                Atom::known("erlang"),
                Atom::known("node"),
                Vec::<Term>::new(),
            )
            .is_ok(),
            "DFLAG_SPAWN must enable erpc on the connected RPC state machine"
        );
    }

    #[test]
    fn absent_spawn_flag_disables_erpc() {
        let mut rpc =
            rpc_from_negotiated_flags(local_caller(), DFlags::default().clear(DFlag::Spawn));

        assert!(
            rpc.erpc_cast(
                Atom::known("erlang"),
                Atom::known("node"),
                Vec::<Term>::new(),
            )
            .is_err(),
            "erpc must remain disabled when DFLAG_SPAWN was not negotiated"
        );
    }
}
