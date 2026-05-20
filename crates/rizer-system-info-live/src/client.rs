//! `SystemInfoLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;
use rizer_system_info::{
    MemorySnapshot, MemoryType, NodeFilter, NodeInfo, NodesInfoOptions, RpcEnvelope, StatisticsKey,
    StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey, SystemInfoValue,
    apply_system_info_value, encode_memory_call, encode_memory_one_call, encode_nodes_call,
    encode_nodes_filtered_call, encode_nodes_with_info_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call, parse_memory_one_reply, parse_memory_reply,
    parse_nodes_reply, parse_nodes_with_info_reply, parse_statistics_reply,
    parse_system_flag_reply, parse_system_info_reply,
};

use crate::error::SystemInfoLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying VM-wide information.
///
/// Wraps `erlang:system_info/1`, `erlang:system_flag/2`,
/// `erlang:statistics/1`, `erlang:memory/0,1`, and `erlang:nodes/0,1,2`
/// via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`SystemInfoLive::connect`].
pub struct SystemInfoLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl SystemInfoLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for system-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SystemInfoLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(SystemInfoLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        })
    }
}

impl<A: Adapter> SystemInfoLive<A> {
    /// Build a `SystemInfoLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`SystemInfoLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SystemInfoLiveError::RpcTimeout`]).
    /// Defaults to [`DEFAULT_RPC_TIMEOUT`] (5s).
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `SystemInfoLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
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
    ) -> Result<SystemInfoValue, SystemInfoLiveError> {
        let env = encode_system_info_call(key);
        let reply = self.run_rpc(env)?;
        parse_system_info_reply(reply, key, "erlang:system_info").map_err(Into::into)
    }

    /// Query `erlang:system_info/1` for multiple keys, assembling a [`SystemInfo`].
    ///
    /// **N round trips**: the BIF takes one key per call; this wrapper loops on
    /// the local side. N keys = N round trips. Callers wanting batched fetches
    /// accept the per-call cost. A single decode error short-circuits and returns
    /// immediately; the connection remains usable.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
    pub fn system_info_many(
        &mut self,
        keys: &[SystemInfoKey],
    ) -> Result<SystemInfo, SystemInfoLiveError> {
        let mut info = SystemInfo::default();
        for &key in keys {
            let val = self.system_info(key)?;
            apply_system_info_value(&mut info, key, val);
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
    ) -> Result<StatisticsValue, SystemInfoLiveError> {
        let env = encode_statistics_call(key);
        let reply = self.run_rpc(env)?;
        parse_statistics_reply(reply, key, "erlang:statistics").map_err(Into::into)
    }

    // ----- memory -----

    /// Query `erlang:memory()` -- full snapshot of all memory categories.
    ///
    /// Returns a [`MemorySnapshot`] with `Option<u64>` per category.
    /// Unknown categories from newer OTP releases are silently ignored.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/0`, lines 13018-13035.
    pub fn memory(&mut self) -> Result<MemorySnapshot, SystemInfoLiveError> {
        let env = encode_memory_call();
        let reply = self.run_rpc(env)?;
        parse_memory_reply(reply, "erlang:memory").map_err(Into::into)
    }

    /// Query `erlang:memory(Type)` for a single memory category.
    ///
    /// Returns a `u64` byte count for the requested type.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/1`, lines 13062-13099.
    pub fn memory_one(&mut self, ty: MemoryType) -> Result<u64, SystemInfoLiveError> {
        let env = encode_memory_one_call(ty);
        let reply = self.run_rpc(env)?;
        parse_memory_one_reply(reply, ty, "erlang:memory").map_err(Into::into)
    }

    // ----- nodes -----

    /// Query `erlang:nodes()` -- visible connected nodes.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/0`, lines 11530-11639.
    pub fn nodes(&mut self) -> Result<Vec<NodeName>, SystemInfoLiveError> {
        let env = encode_nodes_call();
        let reply = self.run_rpc(env)?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filter)` -- filtered node list.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/1`, lines 11530-11639.
    pub fn nodes_filtered(
        &mut self,
        filter: NodeFilter,
    ) -> Result<Vec<NodeName>, SystemInfoLiveError> {
        let env = encode_nodes_filtered_call(&filter);
        let reply = self.run_rpc(env)?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filters, Options)` -- filtered node list with per-node info.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11530-11639.
    pub fn nodes_with_info(
        &mut self,
        filter: NodeFilter,
        opts: NodesInfoOptions,
    ) -> Result<Vec<NodeInfo>, SystemInfoLiveError> {
        let env = encode_nodes_with_info_call(&filter, &opts);
        let reply = self.run_rpc(env)?;
        parse_nodes_with_info_reply(reply, &filter, &opts, "erlang:nodes").map_err(Into::into)
    }

    // ----- system_flag -----

    /// Set a VM-wide flag and return its previous value.
    ///
    /// Only the typed [`SystemFlag`] variants are exposed; long-tail flags
    /// are deferred. The BIF returns the previous flag value directly (not
    /// wrapped in `{ok, ...}`).
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`, lines 9912-9975.
    pub fn system_flag(
        &mut self,
        flag: SystemFlag,
    ) -> Result<SystemFlagPrevious, SystemInfoLiveError> {
        let env = encode_system_flag_call(&flag).map_err(SystemInfoLiveError::from)?;
        let reply = self.run_rpc(env)?;
        parse_system_flag_reply(reply, &flag, "erlang:system_flag").map_err(Into::into)
    }

    // ----- convenience -----

    /// Equivalent to `system_info(SchedulersOnline)` with the integer cast to `u32`.
    ///
    /// One round trip. Sugar over the typed `system_info` call.
    pub fn schedulers_online(&mut self) -> Result<u32, SystemInfoLiveError> {
        let val = self.system_info(SystemInfoKey::SchedulersOnline)?;
        match val {
            SystemInfoValue::UnsignedInteger(n) => {
                u32::try_from(n).map_err(|_| SystemInfoLiveError::DecodeKey {
                    call: "erlang:system_info",
                    key: rizer_system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                    got: rizer_system_info::TermDescription::Integer(n as i64),
                })
            }
            _other => Err(SystemInfoLiveError::DecodeKey {
                call: "erlang:system_info",
                key: rizer_system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                got: rizer_system_info::TermDescription::OtherShape,
            }),
        }
    }

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, SystemInfoLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), SystemInfoLiveError> {
    adapter
        .send(msg)
        .map_err(|e| SystemInfoLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, SystemInfoLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| SystemInfoLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, SystemInfoLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(SystemInfoLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(SystemInfoLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(SystemInfoLiveError::NodeDown { call: label }),
        }
    }
}
