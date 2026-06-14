//! `ClusterClient` -- connection-owning blocking client over `erly-cluster::Session`.
//!
//! # Why this crate does not build on `erly-rpc-blocking::BlockingClient`
//!
//! Most `-blocking` crates are thin newtypes over `BlockingClient<A, E>`, which owns
//! `adapter` + `rpc` and exposes `run_rpc(env)` for a single round-trip.
//! That works when each verb is "build one envelope, send, decode reply".
//!
//! `erly-cluster::Session<'a, A>` is different: it is a borrow-based
//! aggregator that constructs over `&'a mut Rpc` and `&'a mut A`. The session
//! owns each verb's encode/drive/decode pipeline, including multi-step probes
//! (`probe_companion` before `ets_first_keys`) and `drive_codec` delegation.
//! Fitting Session into `BlockingClient`'s `run_rpc(env)` slot would require
//! either a wrapper that re-implements Session's drive loop or a redesign of
//! Session's internals -- both worse than owning the fields directly.
//!
//! `ClusterClient` therefore holds `adapter` and `rpc` directly and constructs
//! a short-lived `Session<'_, A>` from `&mut self` borrows for each call.
//! Same category as `erly-cover-blocking`, which the roadmap notes "stays
//! separate from the base" for analogous composition reasons.

use std::time::Duration;

use erly_cluster::{Session, app, code, ets, process, system};
use erly_erldist::{HandshakeIdentity, PeerInfo};
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc};
use erly_symbols::{Atom, NodeName, Pid};

use crate::error::{ClusterClientError, map_session_error};

/// Default per-RPC timeout: 5s (matches `Session`'s common pattern).
///
/// Multi-RPC methods such as [`ClusterClient::system_info`] apply this
/// deadline to each underlying round trip, not to the aggregate method.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// A connection-owning live client for BEAM-cluster introspection.
///
/// Wraps [`erly_cluster::Session`], which is the canonical sans-io
/// aggregator for cluster RPC verbs. Each method on `ClusterClient` constructs
/// a local `Session` over `&mut self`'s borrows of `adapter` + `rpc`,
/// delegates to the corresponding `Session` method, and maps the error.
///
/// Generic over the dist-adapter `A` so tests can substitute a recording
/// mock. Production code uses the default [`DistConnection`] adapter via
/// [`ClusterClient::connect`].
pub struct ClusterClient<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    timeout: Duration,
}

impl ClusterClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for cluster queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], synthesises the local-caller
    /// identity for the [`Rpc`] state machine, and sets the default per-call
    /// timeout to [`DEFAULT_TIMEOUT`] (5s).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ClusterClientError> {
        let lc = LocalCaller::try_from(local)?;
        let conn = erly_erldist_blocking::connect(local, peer, cookie, options)?;
        let peer_info = conn.peer().clone();
        Ok(Self::with_adapter(conn, Rpc::new(lc, false), peer_info))
    }
}

impl<A: Adapter> ClusterClient<A>
where
    A::Error: std::error::Error + Send + Sync + 'static,
{
    /// Build a `ClusterClient` from caller-supplied parts.
    ///
    /// Composition point for non-default adapters: tests substitute a
    /// recording `erly_otp_harness::mock::MockAdapter`; Node-bound
    /// constructors (per ADR 0025, on `erly-node-blocking`) build the adapter and
    /// `Rpc` themselves, then call this.
    ///
    /// The `peer_info` value is part of that caller-supplied authenticated
    /// triple. Generic [`Adapter`] implementations do not expose peer identity,
    /// so this constructor cannot validate it. The concrete [`connect`](Self::connect)
    /// path derives `peer_info` from the established [`DistConnection`].
    ///
    /// The default per-RPC timeout is [`DEFAULT_TIMEOUT`] (5s).
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// The remote peer identity.
    ///
    /// Validated by [`connect`](Self::connect) for the concrete
    /// [`DistConnection`] path; caller-supplied for [`with_adapter`](Self::with_adapter).
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to dropping the client; surfaced for
    /// symmetry with `erly-erldist-blocking::DistConnection::close`.
    pub fn close(self) {
        drop(self);
    }

    /// Override the default per-RPC timeout.
    ///
    /// Applies to every subsequent RPC round trip on this client. Multi-RPC
    /// methods such as [`system_info`](Self::system_info) may therefore wait
    /// up to this timeout once per requested key. Initial default: 5s.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    // ------------------------------------------------------------------
    // Liveness probe
    // ------------------------------------------------------------------

    /// Zero-side-effect liveness probe via `erlang:node/0`.
    ///
    /// Returns the peer's own node name atom. Matches the `probe()` convention
    /// adopted across the `-live` family. Used as the sentinel for
    /// `erly_otp_harness::OtpFixture::connect_live_with_retry`.
    ///
    /// A probe call (typically wrapped in `connect_live_with_retry`) absorbs
    /// the fresh-connection `NodeDown` race documented on `Session::probe`.
    pub fn probe(&mut self) -> Result<Atom, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .probe(self.timeout)
            .map_err(|e| map_session_error(e, "probe"))
    }

    // ------------------------------------------------------------------
    // process verbs
    // ------------------------------------------------------------------

    /// Call `erlang:processes/0` and return the list of all pids.
    pub fn process_list(&mut self) -> Result<Vec<Pid>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .process_list(self.timeout)
            .map_err(|e| map_session_error(e, "process_list"))
    }

    /// Call `erlang:process_info/2` for `pid` with `keys`.
    ///
    /// Returns `Ok(None)` if the process has exited (OTP returns the atom
    /// `undefined`); `Ok(Some(info))` otherwise.
    pub fn process_info(
        &mut self,
        pid: Pid,
        keys: process::ProcessInfoKeys,
    ) -> Result<Option<process::ProcessInfo>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .process_info(pid, keys, self.timeout)
            .map_err(|e| map_session_error(e, "process_info"))
    }

    /// Call `erlang:registered/0` and return the registered names.
    pub fn registered(&mut self) -> Result<Vec<process::RegisteredEntry>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .registered(self.timeout)
            .map_err(|e| map_session_error(e, "registered"))
    }

    /// Call `erlang:whereis/1` for `name`.
    ///
    /// `WhereisTarget` carries either the resolved pid or port; OTP's
    /// `erlang:whereis/1` returns `pid() | port() | undefined`.
    pub fn whereis(
        &mut self,
        name: Atom,
    ) -> Result<Option<process::WhereisTarget>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .whereis(name, self.timeout)
            .map_err(|e| map_session_error(e, "whereis"))
    }

    /// Call `erlang:is_process_alive/1` for `pid`.
    pub fn is_alive(&mut self, pid: Pid) -> Result<bool, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .is_alive(pid, self.timeout)
            .map_err(|e| map_session_error(e, "is_alive"))
    }

    // ------------------------------------------------------------------
    // app verbs
    // ------------------------------------------------------------------

    /// Call `application:which_applications/0`.
    pub fn which_applications(&mut self) -> Result<Vec<app::ApplicationEntry>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .which_applications(self.timeout)
            .map_err(|e| map_session_error(e, "which_applications"))
    }

    /// Call `application:loaded_applications/0`.
    pub fn loaded_applications(
        &mut self,
    ) -> Result<Vec<app::ApplicationEntry>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .loaded_applications(self.timeout)
            .map_err(|e| map_session_error(e, "loaded_applications"))
    }

    /// Call `supervisor:which_children/1` for `root` (one level only).
    pub fn supervision_tree(
        &mut self,
        root: app::SupervisorRef,
    ) -> Result<app::SupervisionTree, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .supervision_tree(root, self.timeout)
            .map_err(|e| map_session_error(e, "supervision_tree"))
    }

    /// Call `application_controller:get_master/1` for `app`.
    pub fn application_master(
        &mut self,
        app_name: Atom,
    ) -> Result<Option<Pid>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .application_master(app_name, self.timeout)
            .map_err(|e| map_session_error(e, "application_master"))
    }

    /// Call `application_master:get_child/1` for an application master.
    pub fn application_master_child(
        &mut self,
        master: Pid,
    ) -> Result<Option<Pid>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .application_master_child(master, self.timeout)
            .map_err(|e| map_session_error(e, "application_master_child"))
    }

    /// Call `supervisor:count_children/1` for `root`.
    pub fn count_children(
        &mut self,
        root: app::SupervisorRef,
    ) -> Result<app::ChildCounts, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .count_children(root, self.timeout)
            .map_err(|e| map_session_error(e, "count_children"))
    }

    // ------------------------------------------------------------------
    // code verbs
    // ------------------------------------------------------------------

    /// Call `code:all_loaded/0`.
    pub fn code_all_loaded(&mut self) -> Result<Vec<code::ModuleEntry>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .code_all_loaded(self.timeout)
            .map_err(|e| map_session_error(e, "code_all_loaded"))
    }

    /// Call `code:module_status/0`.
    pub fn code_module_status_all(
        &mut self,
    ) -> Result<Vec<(Atom, code::ModuleStatus)>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .code_module_status_all(self.timeout)
            .map_err(|e| map_session_error(e, "code_module_status_all"))
    }

    // ------------------------------------------------------------------
    // ets verbs
    // ------------------------------------------------------------------

    /// Call `ets:all/0`.
    pub fn ets_all(&mut self) -> Result<Vec<ets::EtsTableId>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .ets_all(self.timeout)
            .map_err(|e| map_session_error(e, "ets_all"))
    }

    /// Call `ets:info/1` for `table`, filtered to `keys`.
    pub fn ets_info(
        &mut self,
        table: ets::EtsTableId,
        keys: ets::EtsInfoKeys,
    ) -> Result<ets::EtsInfo, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .ets_info(table, keys, self.timeout)
            .map_err(|e| map_session_error(e, "ets_info"))
    }

    /// Call `ets:info(Table, fixed)` -- whether the table is currently fixed.
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub fn ets_fixed(
        &mut self,
        table: ets::EtsTableId,
    ) -> Result<Option<bool>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .ets_fixed(table, self.timeout)
            .map_err(|e| map_session_error(e, "ets_fixed"))
    }

    /// Call `ets:info(Table, safe_fixed_monotonic_time)`.
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub fn ets_fixation(
        &mut self,
        table: ets::EtsTableId,
    ) -> Result<Option<ets::EtsFixation>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .ets_fixation(table, self.timeout)
            .map_err(|e| map_session_error(e, "ets_fixation"))
    }

    /// Call `erly_companion:ets_first_keys/2` to retrieve up to `max` keys
    /// from `table` in traversal order.
    ///
    /// Requires the `erly_companion` module to be loaded on the peer node
    /// (e.g. via `erly-anchor`). Probes with `code:which(erly_companion)`
    /// first; surfaces `Cluster(SessionError::Cluster(CompanionRequired))`
    /// when the module is absent.
    pub fn ets_first_keys(
        &mut self,
        table: ets::EtsTableId,
        max: usize,
    ) -> Result<Vec<Term>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .ets_first_keys(table, max, self.timeout)
            .map_err(|e| map_session_error(e, "ets_first_keys"))
    }

    // ------------------------------------------------------------------
    // system verbs
    // ------------------------------------------------------------------

    /// Call `erlang:system_info/1` for a single key.
    pub fn system_info_one(
        &mut self,
        key: system::SystemInfoKey,
    ) -> Result<system::SystemInfoValue, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .system_info_one(key, self.timeout)
            .map_err(|e| map_session_error(e, "system_info_one"))
    }

    /// Call `erlang:system_info/1` for each key in `keys`, assembling a
    /// `SystemInfo`.
    ///
    /// Issues N sequential round trips (one per key). The client timeout is a
    /// per-RPC deadline, so the aggregate method can wait up to
    /// `keys.len() * timeout` in the worst case.
    pub fn system_info(
        &mut self,
        keys: &[system::SystemInfoKey],
    ) -> Result<system::SystemInfo, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .system_info(keys, self.timeout)
            .map_err(|e| map_session_error(e, "system_info"))
    }

    /// Call `erlang:memory/0`.
    pub fn memory(&mut self) -> Result<system::MemorySnapshot, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .memory(self.timeout)
            .map_err(|e| map_session_error(e, "memory"))
    }

    /// Call `erlang:statistics/1` for `key`.
    pub fn statistics(
        &mut self,
        key: system::StatisticsKey,
    ) -> Result<system::StatisticsValue, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .statistics(key, self.timeout)
            .map_err(|e| map_session_error(e, "statistics"))
    }

    /// Call `erlang:system_info(schedulers_online)`.
    pub fn schedulers_online(&mut self) -> Result<u32, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .schedulers_online(self.timeout)
            .map_err(|e| map_session_error(e, "schedulers_online"))
    }

    /// Call `erlang:nodes/0`.
    pub fn nodes(&mut self) -> Result<Vec<erly_symbols::NodeName>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .nodes(self.timeout)
            .map_err(|e| map_session_error(e, "nodes"))
    }

    /// Call `erlang:nodes(Filter)`.
    pub fn nodes_filtered(
        &mut self,
        filter: system::NodeFilter,
    ) -> Result<Vec<erly_symbols::NodeName>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .nodes_filtered(filter, self.timeout)
            .map_err(|e| map_session_error(e, "nodes_filtered"))
    }

    /// Call `erlang:nodes(connected)` -- visible AND hidden peers.
    ///
    /// `nodes/0` returns only visible (published) peers. Hidden initiator-side
    /// clients (no `DFLAG_PUBLISHED`) are invisible to `nodes/0`. Use this
    /// method for partition detection and topology surveys that must account
    /// for hidden peers.
    pub fn nodes_connected(&mut self) -> Result<Vec<erly_symbols::NodeName>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .nodes_connected(self.timeout)
            .map_err(|e| map_session_error(e, "nodes_connected"))
    }

    /// Call `erlang:system_flag(Flag, Value)`.
    pub fn system_flag(
        &mut self,
        flag: system::SystemFlag,
    ) -> Result<system::SystemFlagPrevious, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .system_flag(flag, self.timeout)
            .map_err(|e| map_session_error(e, "system_flag"))
    }

    // ------------------------------------------------------------------
    // net_kernel codec verbs
    // ------------------------------------------------------------------

    /// Call `net_kernel:get_state/0` and decode the distribution state map.
    ///
    /// Requires OTP 25.0 or later.
    pub fn net_kernel_state(&mut self) -> Result<erly_net_kernel::DistState, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .net_kernel_state(self.timeout)
            .map_err(|e| map_session_error(e, "net_kernel_state"))
    }

    /// Call `net_kernel:nodename/0` and return the peer's node name.
    ///
    /// Returns [`erly_net_kernel::NodeName::Named`] when the remote
    /// `net_kernel` gen_server is running, or
    /// [`erly_net_kernel::NodeName::Ignored`] when it is unavailable
    /// (the `ignored` sentinel from `retry_request_maybe/1`).
    pub fn peer_node_name(&mut self) -> Result<erly_net_kernel::NodeName, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .peer_node_name(self.timeout)
            .map_err(|e| map_session_error(e, "peer_node_name"))
    }

    /// Call `net_kernel:get_net_ticktime/0` and return the tick-time setting.
    pub fn net_ticktime(&mut self) -> Result<erly_net_kernel::NetTicktime, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .net_ticktime(self.timeout)
            .map_err(|e| map_session_error(e, "net_ticktime"))
    }

    // ------------------------------------------------------------------
    // global codec verbs
    // ------------------------------------------------------------------

    /// Call `global:registered_names/0` and return the list of globally
    /// registered names as raw terms.
    pub fn globally_registered_names(&mut self) -> Result<Vec<Term>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .globally_registered_names(self.timeout)
            .map_err(|e| map_session_error(e, "globally_registered_names"))
    }

    /// Call `global:whereis_name(name)` and return the registered pid if found.
    pub fn whereis_globally(&mut self, name: Term) -> Result<Option<Pid>, ClusterClientError> {
        let mut session = Session::new(&mut self.rpc, &mut self.adapter);
        session
            .whereis_globally(name, self.timeout)
            .map_err(|e| map_session_error(e, "whereis_globally"))
    }
}
