//! Read-only BEAM-cluster introspection toolkit.
//!
//! A single crate with four submodules (`process`, `app`, `ets`, `system`)
//! plus a `Session` ergonomics layer. Each submodule exposes typed functions
//! that build `rpc:call` requests and supply the corresponding reply parser.
//!
//! ## Sans-io contract
//!
//! Every submodule entry point returns a
//! `(PendingId, DistMessage, ReplyParser<T>)` triple:
//!
//! 1. Call the cluster-side verb to get the triple.
//! 2. Send the `DistMessage` over your connection.
//! 3. Poll until `Rpc::poll(pending_id)` is `Ready(reply)`.
//! 4. Hand the `reply` to `ReplyParser::parse` to get the typed result.
//!
//! The `Session` ergonomics layer collapses these four steps into one call
//! for the synchronous case (enabled by the `blocking` feature).
//!
//! ## Features
//!
//! - `blocking`: gates `impl Adapter for rizer_erldist_blocking::DistConnection`
//!   and the `Session` convenience wrapper.
//!
//! See `docs/crates/rizer-cluster.md` for full scope, performance budget,
//! test strategy, and open questions.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parsers;

pub mod app;
pub mod code;
pub mod ets;
pub mod process;
pub mod system;

pub use error::{ClusterError, ReplyParseError, SessionError, TermDescription};

pub use rizer_erldist::{DistEvent, DistMessage};
pub use rizer_rpc::{PendingId, Status};

// ---------------------------------------------------------------------------
// ReplyParser<T>
// ---------------------------------------------------------------------------

/// A one-shot parser that converts a raw ETF `Term` into a typed value.
///
/// Returned as part of the `(PendingId, DistMessage, ReplyParser<T>)` triple
/// by every submodule verb. Call [`ReplyParser::parse`] with the `Term`
/// retrieved from `Rpc::poll` to get the typed result.
///
/// The inner function is `Box<dyn FnOnce(Term) -> ...>` so each verb can
/// capture per-call state (e.g. the requested key list for proplist parsing)
/// without a per-verb concrete type explosion.
/// `Box<dyn FnOnce>` is appropriate at this perf budget: the crate's own
/// work is microseconds, dwarfed by the RPC round trip.
pub struct ReplyParser<T> {
    parse_fn:
        Box<dyn FnOnce(rizer_etf::Term) -> Result<T, ReplyParseError> + Send + Sync + 'static>,
}

impl<T> ReplyParser<T> {
    /// Construct a `ReplyParser` from a parsing closure.
    pub(crate) fn new<F>(f: F) -> Self
    where
        F: FnOnce(rizer_etf::Term) -> Result<T, ReplyParseError> + Send + Sync + 'static,
    {
        ReplyParser {
            parse_fn: Box::new(f),
        }
    }

    /// Consume the parser and decode `reply` into the typed result.
    ///
    /// This is the final step in the sans-io contract: after `Rpc::poll`
    /// returns `Status::Ready(term)`, call `parser.parse(term)` to get the
    /// typed value.
    pub fn parse(self, reply: rizer_etf::Term) -> Result<T, ReplyParseError> {
        (self.parse_fn)(reply)
    }
}

impl<T> std::fmt::Debug for ReplyParser<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReplyParser<{}>", std::any::type_name::<T>())
    }
}

// ---------------------------------------------------------------------------
// Adapter trait
// ---------------------------------------------------------------------------

// The canonical `Adapter` trait lives in `rizer-erldist` (sans-io tier) so
// `cluster::Session` stays generic over any transport without pulling
// `rizer-erldist-blocking`'s I/O machinery into this crate. The
// `impl Adapter for DistConnection` lives in `rizer-erldist-blocking`
// alongside `DistConnection` itself; consumers wanting the blocking
// shape add `rizer-erldist-blocking` as their own dep.
pub use rizer_erldist::Adapter;

// ---------------------------------------------------------------------------
// Session<'a, A>
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant};

use rizer_rpc::Rpc;

/// Ergonomics layer that collapses the (build, send, poll, parse) dance
/// into a single method call.
///
/// A `Session` borrows both the `Rpc` state machine and the transport adapter.
/// Each method drives the full round trip: builds the request, sends it,
/// polls until a reply arrives (or the timeout fires), and parses the reply.
///
/// Tools that need to multiplex trace events or other non-RPC work with
/// RPC calls should use the bare submodule APIs and drive the round trip
/// themselves.
///
/// See `docs/crates/rizer-cluster.md` scope doc for design notes.
pub struct Session<'a, A> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
}

impl<'a, A: Adapter> Session<'a, A> {
    /// Create a new `Session` borrowing the RPC state machine and adapter.
    pub fn new(rpc: &'a mut Rpc, adapter: &'a mut A) -> Self {
        Session { rpc, adapter }
    }

    /// Drive one RPC round trip.
    ///
    /// Sends `msg`, polls the adapter until the reply for `pending_id`
    /// arrives, then applies `parser` to decode the reply.
    ///
    /// Internal method shared by all Session::* wrappers. Computes the
    /// deadline from `timeout` and delegates to [`Self::drive_with_deadline`];
    /// callers that need to share a deadline across multiple round trips
    /// (e.g. `ets_first_keys` composing a companion probe with the actual
    /// call) build the `Instant` themselves and call
    /// [`Self::drive_with_deadline`] directly.
    fn drive<T>(
        &mut self,
        pending_id: PendingId,
        msg: DistMessage,
        parser: ReplyParser<T>,
        timeout: Duration,
    ) -> Result<T, SessionError<A::Error>> {
        let deadline = Instant::now() + timeout;
        self.drive_with_deadline(pending_id, msg, parser, deadline)
    }

    /// Drive one RPC round trip against the given absolute `deadline`.
    ///
    /// Identical to [`Self::drive`] but takes the deadline directly so a
    /// caller composing multiple round trips can apply a single
    /// caller-supplied budget across the whole sequence rather than each
    /// step computing a fresh budget from a `Duration`.
    fn drive_with_deadline<T>(
        &mut self,
        pending_id: PendingId,
        msg: DistMessage,
        parser: ReplyParser<T>,
        deadline: Instant,
    ) -> Result<T, SessionError<A::Error>> {
        // Short-circuit on a once-closed connection so post-NodeDown calls
        // surface the same `NodeDown` shape as the call that first observed
        // the close. Without this, the adapter's `send` returns its own
        // closed error and the consumer would see `Adapter(_)` for every
        // call after the first, breaking reconnect logic that matches on
        // `NodeDown`. See `rizer-rpc::Rpc::close_reason`.
        if let Some(reason) = self.rpc.close_reason().copied() {
            self.rpc.cancel(pending_id);
            return Err(SessionError::NodeDown {
                reason: Some(reason),
            });
        }
        self.adapter.send(msg).map_err(SessionError::Adapter)?;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(pending_id);
                return Err(SessionError::Timeout);
            }

            let events = self
                .adapter
                .poll(remaining.min(Duration::from_millis(200)))
                .map_err(SessionError::Adapter)?;

            let close_reason = observe_close_reason(&events);
            for event in &events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                self.adapter.send(out).map_err(SessionError::Adapter)?;
            }

            match self.rpc.poll(pending_id) {
                Status::Ready(reply) => {
                    // Check for {badrpc, Reason} before handing to the parser.
                    if let Some(reason) = parsers::is_badrpc(&reply) {
                        return Err(SessionError::BadRpc(reason.clone()));
                    }
                    return parser
                        .parse(reply)
                        .map_err(|reason| SessionError::BadReply { reason });
                }
                Status::Pending => {
                    if Instant::now() >= deadline {
                        self.rpc.cancel(pending_id);
                        return Err(SessionError::Timeout);
                    }
                }
                Status::Unknown => {
                    return Err(SessionError::NodeDown {
                        reason: close_reason,
                    });
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // process verbs
    // -------------------------------------------------------------------

    /// Call `erlang:processes/0` and return the list of all pids.
    pub fn process_list(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<rizer_symbols::Pid>, SessionError<A::Error>> {
        let (id, msg, parser) = process::list(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:process_info/2` for `pid` with `keys`.
    ///
    /// Returns `Ok(None)` if the process has exited (the BIF replied
    /// with the literal atom `undefined`); `Ok(Some(info))` otherwise.
    pub fn process_info(
        &mut self,
        pid: rizer_symbols::Pid,
        keys: process::ProcessInfoKeys,
        timeout: Duration,
    ) -> Result<Option<process::ProcessInfo>, SessionError<A::Error>> {
        let (id, msg, parser) =
            process::info(self.rpc, pid, keys).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:registered/0` and return the registered names.
    pub fn registered(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<process::RegisteredEntry>, SessionError<A::Error>> {
        let (id, msg, parser) = process::registered(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:whereis/1` for `name`.
    ///
    /// Returns `Ok(Some(WhereisTarget::Pid(pid)))` for a name registered to
    /// a process, `Ok(Some(WhereisTarget::Port(port)))` for a name
    /// registered to a port, or `Ok(None)` for an unregistered name
    /// (`erts/preloaded/src/erlang.erl` whereis/1 spec:
    /// `pid() | port() | undefined`).
    pub fn whereis(
        &mut self,
        name: rizer_symbols::Atom,
        timeout: Duration,
    ) -> Result<Option<process::WhereisTarget>, SessionError<A::Error>> {
        let (id, msg, parser) = process::whereis(self.rpc, name).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:is_process_alive/1` for `pid`.
    pub fn is_alive(
        &mut self,
        pid: rizer_symbols::Pid,
        timeout: Duration,
    ) -> Result<bool, SessionError<A::Error>> {
        let (id, msg, parser) = process::is_alive(self.rpc, pid).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // app verbs
    // -------------------------------------------------------------------

    /// Call `application:which_applications/0`.
    pub fn which_applications(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<app::ApplicationEntry>, SessionError<A::Error>> {
        let (id, msg, parser) = app::which_applications(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application:loaded_applications/0`.
    pub fn loaded_applications(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<app::ApplicationEntry>, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::loaded_applications(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `supervisor:which_children/1` for `root` (one level only).
    pub fn supervision_tree(
        &mut self,
        root: app::SupervisorRef,
        timeout: Duration,
    ) -> Result<app::SupervisionTree, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::supervision_tree(self.rpc, root).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `supervisor:count_children/1` for `root`.
    pub fn count_children(
        &mut self,
        root: app::SupervisorRef,
        timeout: Duration,
    ) -> Result<app::ChildCounts, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::count_children(self.rpc, root).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application_controller:get_master/1` for `app`.
    pub fn application_master(
        &mut self,
        app_name: rizer_symbols::Atom,
        timeout: Duration,
    ) -> Result<Option<rizer_symbols::Pid>, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::application_master(self.rpc, app_name).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application_master:get_child/1` for an application master pid.
    ///
    /// Returns the root supervisor pid (`Some(pid)`) or `None` when the
    /// master returns `error` (not yet started or application not running).
    pub fn application_master_child(
        &mut self,
        master: rizer_symbols::Pid,
        timeout: Duration,
    ) -> Result<Option<rizer_symbols::Pid>, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::application_master_child(self.rpc, master).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // ets verbs
    // -------------------------------------------------------------------

    /// Call `ets:all/0`.
    pub fn ets_all(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<ets::EtsTableId>, SessionError<A::Error>> {
        let (id, msg, parser) = ets::all(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `ets:info/1` for `table`, filtered to `keys`.
    pub fn ets_info(
        &mut self,
        table: ets::EtsTableId,
        keys: ets::EtsInfoKeys,
        timeout: Duration,
    ) -> Result<ets::EtsInfo, SessionError<A::Error>> {
        let (id, msg, parser) = ets::info(self.rpc, table, keys).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `ets:info(Table, fixed)` -- whether the table is currently fixed
    /// by any process. `Ok(None)` if the table does not exist.
    pub fn ets_fixed(
        &mut self,
        table: ets::EtsTableId,
        timeout: Duration,
    ) -> Result<Option<bool>, SessionError<A::Error>> {
        let (id, msg, parser) = ets::fixed(self.rpc, table).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `ets:info(Table, safe_fixed_monotonic_time)` -- the table's
    /// fixation state, with the fixation time and per-process hold counts when
    /// fixed. `Ok(None)` if the table does not exist.
    pub fn ets_fixation(
        &mut self,
        table: ets::EtsTableId,
        timeout: Duration,
    ) -> Result<Option<ets::EtsFixation>, SessionError<A::Error>> {
        let (id, msg, parser) = ets::fixation(self.rpc, table).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // system verbs
    // -------------------------------------------------------------------

    /// Call `erlang:system_info/1` for a single key.
    pub fn system_info_one(
        &mut self,
        key: system::SystemInfoKey,
        timeout: Duration,
    ) -> Result<system::SystemInfoValue, SessionError<A::Error>> {
        let (id, msg, parser) =
            system::system_info(self.rpc, key).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:system_info/1` for each key in `keys`, assembling a
    /// `SystemInfo`.
    ///
    /// Issues N sequential round trips (one per key). The per-call perf
    /// budget is "don't be embarrassing" -- see scope doc.
    pub fn system_info(
        &mut self,
        keys: &[system::SystemInfoKey],
        timeout: Duration,
    ) -> Result<system::SystemInfo, SessionError<A::Error>> {
        let mut info = system::SystemInfo::default();
        for key in keys {
            let value = self.system_info_one(key.clone(), timeout)?;
            rizer_system_info::apply_system_info_value(&mut info, key.clone(), value);
        }
        Ok(info)
    }

    /// Call `erlang:memory/0`.
    pub fn memory(
        &mut self,
        timeout: Duration,
    ) -> Result<system::MemorySnapshot, SessionError<A::Error>> {
        let (id, msg, parser) = system::memory(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:statistics/1` for `key`.
    pub fn statistics(
        &mut self,
        key: system::StatisticsKey,
        timeout: Duration,
    ) -> Result<system::StatisticsValue, SessionError<A::Error>> {
        let (id, msg, parser) = system::statistics(self.rpc, key).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:system_flag(Flag, Value)`.
    ///
    /// Returns the previous value of the flag wrapped in a typed
    /// [`system::SystemFlagPrevious`].
    pub fn system_flag(
        &mut self,
        flag: system::SystemFlag,
        timeout: Duration,
    ) -> Result<system::SystemFlagPrevious, SessionError<A::Error>> {
        let (id, msg, parser) =
            system::system_flag(self.rpc, flag).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:nodes(Filter)`.
    pub fn nodes_filtered(
        &mut self,
        filter: system::NodeFilter,
        timeout: Duration,
    ) -> Result<Vec<rizer_symbols::NodeName>, SessionError<A::Error>> {
        let (id, msg, parser) =
            system::nodes_filtered(self.rpc, filter).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:system_info(schedulers_online)`.
    pub fn schedulers_online(&mut self, timeout: Duration) -> Result<u32, SessionError<A::Error>> {
        let (id, msg, parser) =
            system::schedulers_online(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:nodes/0`.
    pub fn nodes(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<rizer_symbols::NodeName>, SessionError<A::Error>> {
        let (id, msg, parser) = system::nodes(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:nodes(connected)` -- visible AND hidden peers.
    ///
    /// `nodes/0` returns visible (published) nodes only; hidden initiator-side
    /// peers (no `DFLAG_PUBLISHED`) are invisible. Partition diagnostics and
    /// consumers that need the full connection set call this instead.
    pub fn nodes_connected(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<rizer_symbols::NodeName>, SessionError<A::Error>> {
        let (id, msg, parser) = system::nodes_connected(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:node/0` -- zero-side-effect readiness probe.
    ///
    /// Returns the peer's own node name atom. Matches the `probe()`
    /// convention adopted across the `-blocking` family
    /// ([`rizer_trace_blocking::TraceClient::probe`],
    /// [`rizer_eprof_blocking::EprofClient::probe`],
    /// [`rizer_fprof_blocking::FprofClient::probe`]).
    ///
    /// Useful for absorbing the fresh-connection `NodeDown` race: under
    /// load, BEAM's `net_kernel` accepts handshakes a beat before the
    /// dist control plane is fully stable, so the first RPC on a brand-
    /// new connection can see `Status::Unknown` (surfaced as
    /// [`SessionError::NodeDown`]). A probe call (typically wrapped in
    /// `rizer_otp_harness::try_with_retry` with a `NodeDown`-tolerant
    /// classifier) is the deterministic readiness sentinel before any
    /// real work.
    pub fn probe(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_symbols::Atom, SessionError<A::Error>> {
        let (id, msg, parser) = system::node(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // code verbs
    // -------------------------------------------------------------------

    /// Call `code:all_loaded/0`.
    ///
    /// Returns a list of all loaded modules with their source locations.
    pub fn code_all_loaded(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<code::ModuleEntry>, SessionError<A::Error>> {
        let (id, msg, parser) = code::all_loaded(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `code:module_status/0`.
    ///
    /// Returns a list of `(module, status)` pairs indicating whether each
    /// loaded module is `Loaded`, `Modified`, or `Removed` relative to what
    /// is on disk.
    pub fn code_module_status_all(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<(rizer_symbols::Atom, code::ModuleStatus)>, SessionError<A::Error>> {
        let (id, msg, parser) = code::module_status_all(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // ets companion verbs
    // -------------------------------------------------------------------

    /// Call `rizer_companion:ets_first_keys/2` to retrieve up to `max` keys
    /// from `table` in traversal order.
    ///
    /// Requires the `rizer_companion` module to be loaded on the peer node
    /// (e.g. via `rizer-anchor`). Probes with `code:which(rizer_companion)`
    /// first; surfaces [`ClusterError::CompanionRequired`] when the module
    /// is absent.
    ///
    /// Keys are returned as raw `Term` values because ETS keys are arbitrary
    /// Erlang terms.
    pub fn ets_first_keys(
        &mut self,
        table: ets::EtsTableId,
        max: usize,
        timeout: Duration,
    ) -> Result<Vec<rizer_etf::Term>, SessionError<A::Error>> {
        // Share the caller's deadline across the probe + the actual call so
        // the total wall-clock budget honours the caller's intent. Computing
        // a fresh deadline per inner call lets the budget approach 2x what
        // the caller passed in. OTP's `rpc:block_call/4` applies a single
        // timeout to the whole operation.
        let deadline = Instant::now() + timeout;
        self.probe_companion(companion_atom(), deadline)?;
        let (id, msg, parser) =
            ets::first_keys(self.rpc, table, max).map_err(SessionError::Cluster)?;
        self.drive_with_deadline(id, msg, parser, deadline)
    }

    // -------------------------------------------------------------------
    // net_kernel codec delegation
    // -------------------------------------------------------------------

    /// Call `net_kernel:get_state/0` and decode the distribution state map.
    ///
    /// Requires OTP 25.0 or later. On OTP 24 and earlier this call returns
    /// `{badrpc, {'EXIT', {undef, ...}}}`, which surfaces as
    /// [`SessionError::BadRpc`].
    pub fn net_kernel_state(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_net_kernel::DistState, SessionError<A::Error>> {
        self.drive_codec(
            rizer_net_kernel::encode_get_state_call(),
            |t, label| rizer_net_kernel::parse_get_state_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `net_kernel:nodename/0` and return the peer's node name.
    ///
    /// Returns [`rizer_net_kernel::NodeName::Named`] when the remote
    /// `net_kernel` gen_server is running, or
    /// [`rizer_net_kernel::NodeName::Ignored`] when it is unavailable
    /// (the `ignored` sentinel from `retry_request_maybe/1` --
    /// `net_kernel.erl` lines 760-771).
    pub fn peer_node_name(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_net_kernel::NodeName, SessionError<A::Error>> {
        self.drive_codec(
            rizer_net_kernel::encode_nodename_call(),
            |t, label| rizer_net_kernel::parse_nodename_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `net_kernel:get_net_ticktime/0` and return the tick-time setting.
    pub fn net_ticktime(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_net_kernel::NetTicktime, SessionError<A::Error>> {
        self.drive_codec(
            rizer_net_kernel::encode_get_net_ticktime_call(),
            |t, label| rizer_net_kernel::parse_get_net_ticktime_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    // -------------------------------------------------------------------
    // global codec delegation
    // -------------------------------------------------------------------

    /// Call `global:registered_names/0` and return the list of globally
    /// registered names as raw terms.
    pub fn globally_registered_names(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<rizer_etf::Term>, SessionError<A::Error>> {
        self.drive_codec(
            rizer_global::encode_registered_names_call(),
            |t, label| rizer_global::parse_registered_names_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `global:whereis_name(name)` and return the registered pid if found.
    pub fn whereis_globally(
        &mut self,
        name: rizer_etf::Term,
        timeout: Duration,
    ) -> Result<Option<rizer_symbols::Pid>, SessionError<A::Error>> {
        self.drive_codec(
            rizer_global::encode_whereis_name_call(name),
            |t, label| rizer_global::parse_whereis_name_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    // -------------------------------------------------------------------
    // Private helpers
    // -------------------------------------------------------------------

    /// Probe that a companion module is loaded on the peer node.
    ///
    /// Issues `code:which(module)` and returns `Ok(())` when the peer has the
    /// module loaded. Returns `Err(SessionError::Cluster(CompanionRequired))`
    /// when `code:which` replies `non_existing`.
    ///
    /// Takes an absolute `deadline` rather than a `Duration` so callers
    /// composing a probe with a follow-up call (e.g. `ets_first_keys`) can
    /// share the caller-supplied budget across both round trips. OTP's
    /// `rpc:block_call/4` applies a single timeout to the entire operation;
    /// computing a fresh deadline per inner call lets the wall-clock budget
    /// approach 2x what the caller passed in.
    fn probe_companion(
        &mut self,
        module: rizer_symbols::Atom,
        deadline: Instant,
    ) -> Result<(), SessionError<A::Error>> {
        let code = known_atom("code");
        let which = known_atom("which");
        let args = rizer_etf::Term::List {
            elements: vec![rizer_etf::Term::Atom(module.clone())],
            tail: Box::new(rizer_etf::Term::Nil),
        };
        let (id, msg) = self.rpc.call(code, which, args);
        self.adapter.send(msg).map_err(SessionError::Adapter)?;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(id);
                return Err(SessionError::Timeout);
            }
            let events = self
                .adapter
                .poll(remaining.min(Duration::from_millis(200)))
                .map_err(SessionError::Adapter)?;
            let close_reason = observe_close_reason(&events);
            for event in &events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                self.adapter.send(out).map_err(SessionError::Adapter)?;
            }
            match self.rpc.poll(id) {
                Status::Ready(reply) => {
                    // Check for {badrpc, Reason} before pattern-matching the
                    // reply, matching the idiom in `drive` and `drive_codec`.
                    // The remote `rex` process can fail to execute the call
                    // (e.g. `system_limit` on spawn, code_server crash, node
                    // going down mid-call); without this check the
                    // `{badrpc, _}` tuple falls through to the default arm
                    // and surfaces as `BadReply { UnexpectedShape }`.
                    if let Some(reason) = parsers::is_badrpc(&reply) {
                        return Err(SessionError::BadRpc(reason.clone()));
                    }
                    match reply {
                        // `non_existing` atom: module not on peer.
                        rizer_etf::Term::Atom(ref a) if a.as_str() == "non_existing" => {
                            return Err(SessionError::Cluster(ClusterError::CompanionRequired {
                                module,
                            }));
                        }
                        // Success: charlist path (STRING_EXT -> List of SmallInteger,
                        // or LIST_EXT for paths > 65535 bytes -- both decode to the
                        // same Term::List shape).
                        // `cover_compiled` / `preloaded` atoms are also success: the
                        // module is reachable, just not backed by a file path.
                        // Nil (empty charlist) is accepted defensively.
                        rizer_etf::Term::List { .. } | rizer_etf::Term::Nil => return Ok(()),
                        rizer_etf::Term::Atom(ref a)
                            if a.as_str() == "cover_compiled" || a.as_str() == "preloaded" =>
                        {
                            return Ok(());
                        }
                        // Anything else is a wire surprise.
                        other => {
                            return Err(SessionError::BadReply {
                                reason: ReplyParseError::UnexpectedShape {
                                    context: "code:which reply",
                                    got: error::describe_term(&other),
                                },
                            });
                        }
                    }
                }
                Status::Pending => {
                    if Instant::now() >= deadline {
                        self.rpc.cancel(id);
                        return Err(SessionError::Timeout);
                    }
                }
                Status::Unknown => {
                    return Err(SessionError::NodeDown {
                        reason: close_reason,
                    });
                }
            }
        }
    }

    /// Drive a codec-delegated RPC call.
    ///
    /// Takes a [`rizer_rpc::RpcEnvelope`] produced by the codec sibling's
    /// encoder. The `parse` closure receives the raw reply term and the call
    /// label and must return `Result<T, ReplyParseError>`.
    fn drive_codec<T, F>(
        &mut self,
        env: rizer_rpc::RpcEnvelope,
        parse: F,
        timeout: Duration,
    ) -> Result<T, SessionError<A::Error>>
    where
        F: FnOnce(rizer_etf::Term, &'static str) -> Result<T, ReplyParseError>,
    {
        let rizer_rpc::RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (id, msg) = self.rpc.call(module, function, args);
        self.adapter.send(msg).map_err(SessionError::Adapter)?;

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(id);
                return Err(SessionError::Timeout);
            }
            let events = self
                .adapter
                .poll(remaining.min(Duration::from_millis(200)))
                .map_err(SessionError::Adapter)?;
            let close_reason = observe_close_reason(&events);
            for event in &events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                self.adapter.send(out).map_err(SessionError::Adapter)?;
            }
            match self.rpc.poll(id) {
                Status::Ready(reply) => {
                    if let Some(reason) = parsers::is_badrpc(&reply) {
                        return Err(SessionError::BadRpc(reason.clone()));
                    }
                    return parse(reply, label).map_err(|reason| SessionError::BadReply { reason });
                }
                Status::Pending => {
                    if Instant::now() >= deadline {
                        self.rpc.cancel(id);
                        return Err(SessionError::Timeout);
                    }
                }
                Status::Unknown => {
                    return Err(SessionError::NodeDown {
                        reason: close_reason,
                    });
                }
            }
        }
    }
}

/// Scan a poll's event batch for a `DistEvent::Closed` and return its
/// `NodeDownReason`.
///
/// The drive loops use this immediately before calling `rpc.on_event`
/// so the reason can be captured before `on_disconnect` purges the
/// pending entry (which is what turns the next `rpc.poll` into
/// [`Status::Unknown`]). A poll typically yields at most one `Closed`
/// per batch (the dist connection emits it exactly once); if multiple
/// were ever observed, the last one wins -- which is fine because the
/// upstream invariant is that subsequent batches carry no further
/// events on a closed connection.
fn observe_close_reason(events: &[DistEvent]) -> Option<rizer_erldist::NodeDownReason> {
    events.iter().rev().find_map(|e| match e {
        DistEvent::Closed { reason } => Some(*reason),
        _ => None,
    })
}

fn known_atom(s: &str) -> rizer_symbols::Atom {
    rizer_symbols::Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

fn companion_atom() -> rizer_symbols::Atom {
    known_atom("rizer_companion")
}
