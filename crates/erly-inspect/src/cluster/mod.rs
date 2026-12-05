//! Typed `rpc:call` requests for BEAM cluster introspection, with reply
//! parsers that decode the OTP terms into Rust values.
//!
//! Each submodule wraps one OTP BIF family: [`process`] (process and
//! registry state), [`app`] (applications and supervision trees),
//! [`ets`] (ETS tables), [`system`] (node-wide system info, memory,
//! statistics, nodes), and [`code`] (loaded modules). Every verb builds
//! a `(PendingId, DistMessage, ReplyParser<T>)` triple: send the message
//! over your dist adapter, poll the RPC state machine until the reply
//! arrives, then call `ReplyParser::parse` for the typed result. The
//! [`Session`] ergonomics layer collapses those steps into one call over
//! any [`Adapter`] implementation.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::cluster::process;
//! use erly_dist::rpc::{LocalCaller, Rpc};
//! use erly_symbols::NodeName;
//! use std::num::NonZeroU32;
//!
//! let local = LocalCaller::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     NonZeroU32::new(1).unwrap(),
//! );
//! let mut rpc = Rpc::new(local, /* spawn_negotiated = */ true);
//!
//! // Build an `erlang:processes/0` request: a pending id, the wire
//! // message, and a parser that decodes the reply into `Vec<Pid>`.
//! let (id, msg, parser) = process::list(&mut rpc).unwrap();
//! let _ = (id, msg, parser);
//! ```
//!
//! ## Background
//!
//! A running Erlang node exposes its state (processes, applications,
//! ETS tables, memory, scheduler counts) through BIFs that other nodes
//! can invoke over the distribution protocol via `rpc:call/4`. This
//! crate encodes those calls as [`erly_etf::Term`] values and decodes
//! the replies into typed structs, so a Rust tool can walk a live
//! cluster without parsing ETF by hand.
//!
//! **Sans-io** means these are pure encode/decode functions: the crate
//! owns no socket and no runtime. Your code feeds it bytes from
//! whatever transport you use, the same way a `gen_server`'s
//! `handle_info` callback is driven by the VM rather than calling
//! `recv` on a socket directly.
//!
//! ## Main entry points
//!
//! **Submodules** (one verb family each): [`process`], [`app`], [`ets`],
//! [`system`], [`code`]. Each exposes free functions returning the
//! sans-io triple.
//!
//! **Ergonomics layer**: [`Session`] borrows an [`Rpc`] state machine
//! and an [`Adapter`], and drives the full send-poll-parse round trip
//! per call. It also surfaces `Timeout`, `NodeDown`, and `BadRpc`
//! failures as typed [`SessionError`] values.
//!
//! **Types and errors**: [`ReplyParser`] (the one-shot decoder),
//! [`ClusterError`] (encode-side), [`ReplyParseError`] (decode-side),
//! [`SessionError`] (drive-loop). Re-exports from the delegated codec
//! modules (`crate::process_info`, `crate::system_info`,
//! `crate::app_runtime`, `crate::code`, `crate::net_kernel`,
//! `crate::global`) live in each submodule.
//!
//! ## Related crates
//!
//! - `erly_inspect::cluster::blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start there if you want typed
//!   replies over a TCP connection without managing the adapter
//!   yourself.
//! - `erly_inspect::cluster::tokio` - async tokio sibling.
//! - `erly_dist::rpc` - the sans-io RPC state machine this crate builds on.
//! - `erly_dist` - the distribution protocol codec and the
//!   [`Adapter`] trait.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]; no threads, no
//! logging, no feature flags. The verbs cover the read-only OTP
//! introspection surface plus `erlang:system_flag/2` (the one mutating
//! BIF that shares this crate's call shape); broader mutation workflows
//! live in the mutation module sibling. Recursive
//! supervision-tree walks return one level per call, and full ETS
//! table scans are driven by the caller.
mod error;
mod parsers;

pub mod app;
pub mod code;
pub mod ets;
pub mod process;
pub mod system;

pub use error::{ClusterError, ReplyParseError, SessionError, TermDescription};

pub use crate::deps::erly_erldist::{DistEvent, DistMessage};
pub use crate::deps::erly_rpc::{PendingId, SpawnNotNegotiated, Status};

// Crate-wide vocabulary. Everything here is spelled by the crate root
// itself -- either in a `Session` / verb signature or in one of the root
// error enums -- so it belongs at the root rather than in one of the
// five domain modules. (Types that *are* domain-owned stay in their
// module: `system::SystemInfo`, `process::ProcessInfo`, and the rest are
// re-exported there and named that way by the signatures that return
// them.)
//
// `NodeDownReason` is carried by `SessionError::NodeDown`;
// `GlobalError` / `NetKernelError` / `NodeNameError` by
// `ReplyParseError::{Global, NetKernel, BadNodeName}`. `Rpc` is the
// first argument of every verb and of `Session::new`. `Term` is what
// `ReplyParser::parse` consumes. `Atom` / `NodeName` / `Pid` / `Port` /
// `Ref` are the identity types the verbs take and return, including
// through `process::WhereisTarget` and `ets::EtsTableId`.
pub use crate::deps::erly_erldist::NodeDownReason;
pub use crate::global::GlobalError;
pub use erly_etf::Term;
// `net_kernel:nodename/0` has its own two-armed answer type, named
// `NodenameOutcome` in the codec so it does not shadow the identity
// `NodeName` re-exported below.
pub use crate::net_kernel::{DistState, NetKernelError, NetTicktime, NodenameOutcome};
pub use erly_symbols::{Atom, NodeName, NodeNameError, Pid, Port, Ref};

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
/// without a per-verb concrete type explosion. One boxed closure per verb
/// call (constructed once, consumed once, off any hot loop) keeps that
/// flexibility without a measured cost to justify erasing it.
pub struct ReplyParser<T> {
    parse_fn: Box<dyn FnOnce(erly_etf::Term) -> Result<T, ReplyParseError> + Send + Sync + 'static>,
}

impl<T> ReplyParser<T> {
    /// Construct a `ReplyParser` from a parsing closure.
    pub(crate) fn new<F>(f: F) -> Self
    where
        F: FnOnce(erly_etf::Term) -> Result<T, ReplyParseError> + Send + Sync + 'static,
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
    pub fn parse(self, reply: erly_etf::Term) -> Result<T, ReplyParseError> {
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

// The canonical `Adapter` trait lives in `erly-dist` (sans-io tier) so
// `cluster::Session` stays generic over any transport without pulling
// `erly-dist`'s I/O machinery into this crate. The
// `impl Adapter for DistConnection` lives in `erly-dist`
// alongside `DistConnection` itself; callers wanting the blocking
// shape add `erly-dist` as their own dep.
pub use crate::deps::erly_erldist::Adapter;

// ---------------------------------------------------------------------------
// Session<'a, A>
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant};

pub use crate::deps::erly_rpc::Rpc;

/// `Instant::now() + timeout` with saturation on overflow.
///
/// The naive `Instant + Duration` panics when the sum is unrepresentable,
/// and the caller-supplied timeout has no upper bound (same shape as
/// `erly_dist::blocking::internal::deadline_after`).
fn deadline_after(timeout: Duration) -> Instant {
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365 * 10))
}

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
        let deadline = deadline_after(timeout);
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
        // closed error and the caller would see `Adapter(_)` for every
        // call after the first, breaking reconnect logic that matches on
        // `NodeDown`. See `erly-dist::Rpc::close_reason`.
        if let Some(reason) = self.rpc.close_reason().cloned() {
            self.rpc.cancel(pending_id);
            return Err(SessionError::NodeDown {
                reason: Some(reason),
            });
        }
        // Refuse admission on an already-expired budget before the send:
        // a shared deadline (e.g. `ets_first_keys`' probe + call) must not
        // submit a leg the caller's budget can no longer cover.
        if Instant::now() >= deadline {
            self.rpc.cancel(pending_id);
            return Err(SessionError::Timeout);
        }
        // Every terminal error below retires the correlation the `rpc.call`
        // registered (mirroring the once-closed short-circuit and the timeout
        // branches): the session borrows a caller-owned `Rpc`, so a leaked
        // awaiting entry would outlive this call.
        if let Err(e) = self.adapter.send(msg) {
            self.rpc.cancel(pending_id);
            return Err(SessionError::Adapter(e));
        }

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(pending_id);
                return Err(SessionError::Timeout);
            }

            let events = match self.adapter.poll(remaining.min(Duration::from_millis(200))) {
                Ok(events) => events,
                Err(e) => {
                    self.rpc.cancel(pending_id);
                    return Err(SessionError::Adapter(e));
                }
            };

            let close_reason = observe_close_reason(&events);
            for event in events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                if let Err(e) = self.adapter.send(out) {
                    self.rpc.cancel(pending_id);
                    return Err(SessionError::Adapter(e));
                }
            }

            match self.rpc.poll(pending_id) {
                Status::Ready(mut reply) => {
                    // An already-delivered reply wins over wall-clock expiry:
                    // the event batch above can resolve the entry after the
                    // deadline passed but before this poll. This mirrors
                    // OTP's `gen:call` receive, which selects the reply arm
                    // in the same receive that observes the timeout -- a
                    // reply the remote already delivered is observable data,
                    // not the race the deadline guards. `probe_companion`
                    // and `drive_codec` apply the same precedence.
                    //
                    // Check for {badrpc, Reason} before handing to the parser.
                    if let Some(reason) = parsers::take_badrpc_reason(&mut reply) {
                        return Err(SessionError::BadRpc(reason));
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
    ) -> Result<Vec<erly_symbols::Pid>, SessionError<A::Error>> {
        let (id, msg, parser) = process::list(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:process_info/2` for `pid` with `keys`.
    ///
    /// Returns `Ok(None)` if the process has exited (the BIF replied
    /// with the literal atom `undefined`); `Ok(Some(info))` otherwise.
    pub fn process_info(
        &mut self,
        pid: erly_symbols::Pid,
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
        name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<Option<process::WhereisTarget>, SessionError<A::Error>> {
        let (id, msg, parser) = process::whereis(self.rpc, name).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:is_process_alive/1` for `pid`.
    ///
    /// The call runs on the peer, so `pid` must identify a process on the
    /// peer node: a pid from another node fails as a remote error (OTP's
    /// `{badrpc, {'EXIT', {badarg, _}}}` envelope, mapped to
    /// [`SessionError::BadRpc`]), and a pid from a previous incarnation of
    /// the peer reports `false`. The result never describes a process on
    /// the caller's own node.
    pub fn is_alive(
        &mut self,
        pid: erly_symbols::Pid,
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
        app_name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<Option<erly_symbols::Pid>, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::application_master(self.rpc, app_name).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application_master:get_child/1` for an application master pid.
    ///
    /// Returns the root supervisor pid (`Some(pid)`) or `None` when the
    /// peer reports the child unavailable: the master is down or
    /// terminating (outstanding requests are answered with `error`), or
    /// the top supervisor process is not alive.
    pub fn application_master_child(
        &mut self,
        master: erly_symbols::Pid,
        timeout: Duration,
    ) -> Result<Option<erly_symbols::Pid>, SessionError<A::Error>> {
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
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub fn ets_info(
        &mut self,
        table: ets::EtsTableId,
        keys: ets::EtsInfoKeys,
        timeout: Duration,
    ) -> Result<Option<ets::EtsInfo>, SessionError<A::Error>> {
        let (id, msg, parser) = ets::info(self.rpc, table, keys).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `ets:info(Table, fixed)`: whether the table is currently fixed
    /// by any process. `Ok(None)` if the table does not exist.
    pub fn ets_fixed(
        &mut self,
        table: ets::EtsTableId,
        timeout: Duration,
    ) -> Result<Option<bool>, SessionError<A::Error>> {
        let (id, msg, parser) = ets::fixed(self.rpc, table).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `ets:info(Table, safe_fixed_monotonic_time)`: the table's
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
    /// Issues N sequential round trips, one per key. `timeout` is a
    /// per-round-trip budget, not a total aggregate budget for the whole
    /// slice; in the worst case the call may wait up to `keys.len() *
    /// timeout`.
    ///
    /// A key the peer rejects with a `badarg` exception (`{badrpc, badarg}`,
    /// `{badrpc, {'EXIT', badarg}}` or `{badrpc, {'EXIT', {badarg, _}}}`)
    /// leaves that field absent on the returned `SystemInfo` and does not
    /// abort the slice; every other error (`Timeout`, `NodeDown`,
    /// `BadReply`, any other `badrpc` reason) returns `Err` immediately
    /// without querying the remaining keys.
    ///
    /// Keys with no typed field in the aggregate (opaque-term keys such as
    /// `cpu_topology`, and the parameterized wordsize variants) are still
    /// queried and decoded, but their value has no field to land in and is
    /// dropped: the returned `SystemInfo` simply lacks them. That is this
    /// slice's documented policy; fetch such keys per-key when the decoded
    /// term itself is needed.
    pub fn system_info(
        &mut self,
        keys: &[system::SystemInfoKey],
        timeout: Duration,
    ) -> Result<system::SystemInfo, SessionError<A::Error>> {
        let mut info = system::SystemInfo::default();
        for key in keys {
            match self.system_info_one(key.clone(), timeout) {
                Ok(value) => {
                    // The value lands in its aggregate field. Keys without a
                    // projection report false here and their decoded value is
                    // dropped, per the documented slice policy above.
                    let _projected =
                        crate::system_info::apply_system_info_value(&mut info, key, value);
                }
                Err(SessionError::BadRpc(reason)) if is_badarg_badrpc_reason(&reason) => {
                    // The peer rejected this key: the field was never read,
                    // so it stays None and the remaining keys still answer.
                }
                Err(e) => return Err(e),
            }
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
    ) -> Result<Vec<erly_symbols::NodeName>, SessionError<A::Error>> {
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
    ) -> Result<Vec<erly_symbols::NodeName>, SessionError<A::Error>> {
        let (id, msg, parser) = system::nodes(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:nodes(connected)`: visible and hidden peers.
    ///
    /// `nodes/0` returns visible (published) nodes only; hidden initiator-side
    /// peers (no `DFLAG_PUBLISHED`) are invisible. Partition diagnostics and
    /// callers that need the full connection set call this instead.
    pub fn nodes_connected(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<erly_symbols::NodeName>, SessionError<A::Error>> {
        let (id, msg, parser) = system::nodes_connected(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:node/0`: a zero-side-effect readiness probe.
    ///
    /// Returns the peer's own node name atom. Useful for absorbing the
    /// fresh-connection `NodeDown` race: under load, BEAM's `net_kernel`
    /// accepts handshakes a beat before the dist control plane is fully
    /// stable, so the first RPC on a brand-new connection can return
    /// [`SessionError::NodeDown`]. Calling `probe` first (with a short
    /// retry loop) is a deterministic readiness check before issuing real
    /// work. Mirrors the `probe()` convention used by the
    /// `erly-*-blocking` client crates.
    pub fn probe(
        &mut self,
        timeout: Duration,
    ) -> Result<erly_symbols::Atom, SessionError<A::Error>> {
        let (id, msg, parser) = system::node(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // code verbs
    // -------------------------------------------------------------------

    /// Call `code:all_loaded/0`.
    ///
    /// Returns a list of all loaded modules with the location of each
    /// module's loaded object code: a file path, `preloaded`,
    /// `cover_compiled`, or another atom label recorded by
    /// `code:load_binary/3`, not the module's source-tree location.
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
    ) -> Result<Vec<(erly_symbols::Atom, code::ModuleStatus)>, SessionError<A::Error>> {
        let (id, msg, parser) = code::module_status_all(self.rpc).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `code:which(module)`.
    ///
    /// Returns the module's source location (`Some(ModuleSource)` for a file
    /// path, `Preloaded`, or `CoverCompiled`), or `None` when the peer's code
    /// server replies `non_existing` (the module is not on its code path).
    pub fn code_which(
        &mut self,
        module: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<Option<code::ModuleSource>, SessionError<A::Error>> {
        let (id, msg, parser) = code::which(self.rpc, module).map_err(SessionError::Cluster)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // ets companion verbs
    // -------------------------------------------------------------------

    /// Call `erly_companion:ets_first_keys/2` to retrieve up to `max` keys
    /// from `table` in traversal order.
    ///
    /// Requires the `erly_companion` module to be resolvable on the peer
    /// (e.g. loaded via `erly_inspect::anchor`). Probes with
    /// `code:which(erly_companion)` first: a peer resolves a module that is
    /// loaded *or* merely present on its code path, so a passing probe
    /// establishes discoverability, not the loaded module's version or
    /// exported surface. Surfaces [`ClusterError::CompanionRequired`] when
    /// the peer's code server replies `non_existing`.
    ///
    /// Keys are returned as raw `Term` values because ETS keys are arbitrary
    /// Erlang terms. The traversal never accumulates OTP's `$end_of_table`
    /// sentinel, so that atom cannot appear in the returned list.
    pub fn ets_first_keys(
        &mut self,
        table: ets::EtsTableId,
        max: usize,
        timeout: Duration,
    ) -> Result<Vec<erly_etf::Term>, SessionError<A::Error>> {
        // Share the caller's deadline across the probe + the actual call so
        // the total wall-clock budget honours the caller's intent. Computing
        // a fresh deadline per inner call lets the budget approach 2x what
        // the caller passed in. OTP's `rpc:block_call/4` applies a single
        // timeout to the whole operation.
        let deadline = deadline_after(timeout);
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
    ) -> Result<crate::net_kernel::DistState, SessionError<A::Error>> {
        self.drive_codec(
            crate::net_kernel::encode_get_state_call(),
            |t, label| crate::net_kernel::parse_get_state_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `net_kernel:nodename/0` and return the peer's node name.
    ///
    /// Returns [`crate::net_kernel::NodenameOutcome::Named`] when the remote
    /// `net_kernel` gen_server is running, or
    /// [`crate::net_kernel::NodenameOutcome::Ignored`] when it is unavailable
    /// (the `ignored` sentinel from `retry_request_maybe/1` --
    /// `net_kernel.erl` lines 760-771).
    pub fn peer_node_name(
        &mut self,
        timeout: Duration,
    ) -> Result<crate::net_kernel::NodenameOutcome, SessionError<A::Error>> {
        self.drive_codec(
            crate::net_kernel::encode_nodename_call(),
            |t, label| crate::net_kernel::parse_nodename_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `net_kernel:get_net_ticktime/0` and return the tick-time setting.
    pub fn net_ticktime(
        &mut self,
        timeout: Duration,
    ) -> Result<crate::net_kernel::NetTicktime, SessionError<A::Error>> {
        self.drive_codec(
            crate::net_kernel::encode_get_net_ticktime_call(),
            |t, label| {
                crate::net_kernel::parse_get_net_ticktime_reply(t, label).map_err(Into::into)
            },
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
    ) -> Result<Vec<erly_etf::Term>, SessionError<A::Error>> {
        self.drive_codec(
            crate::global::encode_registered_names_call(),
            |t, label| crate::global::parse_registered_names_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    /// Call `global:whereis_name(name)` and return the registered pid if found.
    pub fn whereis_globally(
        &mut self,
        name: erly_etf::Term,
        timeout: Duration,
    ) -> Result<Option<erly_symbols::Pid>, SessionError<A::Error>> {
        self.drive_codec(
            crate::global::encode_whereis_name_call(name),
            |t, label| crate::global::parse_whereis_name_reply(t, label).map_err(Into::into),
            timeout,
        )
    }

    // -------------------------------------------------------------------
    // Private helpers
    // -------------------------------------------------------------------

    /// Probe that the peer can resolve a companion module.
    ///
    /// Issues `code:which(module)` and returns `Ok(())` when the peer can
    /// resolve the module: loaded, or found on its code path (`code:which/1`
    /// searches the code path when the module is not loaded,
    /// `lib/kernel/src/code.erl::which/1`). Returns
    /// `Err(SessionError::Cluster(CompanionRequired))` when `code:which`
    /// replies `non_existing`. A passing probe does not by itself
    /// establish the loaded module's version or exported surface.
    ///
    /// Takes an absolute `deadline` rather than a `Duration` so callers
    /// composing a probe with a follow-up call (e.g. `ets_first_keys`) can
    /// share the caller-supplied budget across both round trips. OTP's
    /// `rpc:block_call/4` applies a single timeout to the entire operation;
    /// computing a fresh deadline per inner call lets the wall-clock budget
    /// approach 2x what the caller passed in.
    fn probe_companion(
        &mut self,
        module: erly_symbols::Atom,
        deadline: Instant,
    ) -> Result<(), SessionError<A::Error>> {
        let code = erly_symbols::Atom::known("code");
        let which = erly_symbols::Atom::known("which");
        let args = erly_etf::Term::List {
            elements: vec![erly_etf::Term::Atom(module.clone())],
            tail: Box::new(erly_etf::Term::Nil),
        };
        let (id, msg) = self.rpc.call(code, which, args);
        // Same correlation-retirement contract as `drive_with_deadline`:
        // every terminal error cancels the just-registered pending entry
        // before returning, because the `Rpc` is caller-owned.
        // Once-closed preflight and expired-budget admission gate first,
        // mirroring `drive_with_deadline`: a shared deadline (e.g.
        // `ets_first_keys`) must not submit the probe leg when the caller's
        // budget is already spent.
        if let Some(reason) = self.rpc.close_reason().cloned() {
            self.rpc.cancel(id);
            return Err(SessionError::NodeDown {
                reason: Some(reason),
            });
        }
        if Instant::now() >= deadline {
            self.rpc.cancel(id);
            return Err(SessionError::Timeout);
        }
        if let Err(e) = self.adapter.send(msg) {
            self.rpc.cancel(id);
            return Err(SessionError::Adapter(e));
        }

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(id);
                return Err(SessionError::Timeout);
            }
            let events = match self.adapter.poll(remaining.min(Duration::from_millis(200))) {
                Ok(events) => events,
                Err(e) => {
                    self.rpc.cancel(id);
                    return Err(SessionError::Adapter(e));
                }
            };
            let close_reason = observe_close_reason(&events);
            for event in events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                if let Err(e) = self.adapter.send(out) {
                    self.rpc.cancel(id);
                    return Err(SessionError::Adapter(e));
                }
            }
            match self.rpc.poll(id) {
                Status::Ready(mut reply) => {
                    // Check for {badrpc, Reason} before pattern-matching the
                    // reply, matching the idiom in `drive` and `drive_codec`.
                    // The remote `rex` process can fail to execute the call
                    // (e.g. `system_limit` on spawn, code_server crash, node
                    // going down mid-call); without this check the
                    // `{badrpc, _}` tuple falls through to the default arm
                    // and surfaces as `BadReply { UnexpectedShape }`.
                    if let Some(reason) = parsers::take_badrpc_reason(&mut reply) {
                        return Err(SessionError::BadRpc(reason));
                    }
                    match reply {
                        // `non_existing` atom: module not on peer.
                        erly_etf::Term::Atom(ref a) if a.as_str() == "non_existing" => {
                            return Err(SessionError::Cluster(ClusterError::CompanionRequired {
                                module,
                            }));
                        }
                        // `cover_compiled` / `preloaded` atoms are success: the
                        // module is reachable, just not backed by a file path.
                        erly_etf::Term::Atom(ref a)
                            if a.as_str() == "cover_compiled" || a.as_str() == "preloaded" =>
                        {
                            return Ok(());
                        }
                        // Every other reply follows the typed filename contract
                        // shared with the code module (`code::parse_which_reply`):
                        // a proper charlist of codepoint integers (including the
                        // defensive empty charlist) is a reachable module; an
                        // improper or non-integer list is a wire surprise, not an
                        // availability signal.
                        other => {
                            if crate::code::parse_which_reply(other.clone()).is_ok() {
                                return Ok(());
                            }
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
    /// Takes a [`erly_dist::rpc::RpcEnvelope`] produced by the codec sibling's
    /// encoder. The `parse` closure receives the raw reply term and the call
    /// label and must return `Result<T, ReplyParseError>`.
    fn drive_codec<T, F>(
        &mut self,
        env: crate::deps::erly_rpc::RpcEnvelope,
        parse: F,
        timeout: Duration,
    ) -> Result<T, SessionError<A::Error>>
    where
        F: FnOnce(erly_etf::Term, &'static str) -> Result<T, ReplyParseError>,
    {
        let crate::deps::erly_rpc::RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        // The call's clock origin is method entry: compute the deadline
        // before registering the correlation, so the time spent in initial
        // submission comes out of the caller's budget rather than restarting
        // it (same origin as `drive` / `drive_with_deadline`).
        let deadline = deadline_after(timeout);
        let (id, msg) = self.rpc.call(module, function, args);
        // Same correlation-retirement contract as `drive_with_deadline`:
        // the once-closed preflight and the expired-budget admission gate
        // both cancel the just-registered entry before returning, because
        // the `Rpc` is caller-owned.
        if let Some(reason) = self.rpc.close_reason().cloned() {
            self.rpc.cancel(id);
            return Err(SessionError::NodeDown {
                reason: Some(reason),
            });
        }
        if Instant::now() >= deadline {
            self.rpc.cancel(id);
            return Err(SessionError::Timeout);
        }
        if let Err(e) = self.adapter.send(msg) {
            self.rpc.cancel(id);
            return Err(SessionError::Adapter(e));
        }

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.rpc.cancel(id);
                return Err(SessionError::Timeout);
            }
            let events = match self.adapter.poll(remaining.min(Duration::from_millis(200))) {
                Ok(events) => events,
                Err(e) => {
                    self.rpc.cancel(id);
                    return Err(SessionError::Adapter(e));
                }
            };
            let close_reason = observe_close_reason(&events);
            for event in events {
                self.rpc.on_event(event);
            }
            while let Some(out) = self.rpc.take_outbound() {
                if let Err(e) = self.adapter.send(out) {
                    self.rpc.cancel(id);
                    return Err(SessionError::Adapter(e));
                }
            }
            match self.rpc.poll(id) {
                Status::Ready(mut reply) => {
                    if let Some(reason) = parsers::take_badrpc_reason(&mut reply) {
                        return Err(SessionError::BadRpc(reason));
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
/// were ever observed, the last one wins, which is fine because the
/// upstream invariant is that subsequent batches carry no further
/// events on a closed connection.
fn observe_close_reason(events: &[DistEvent]) -> Option<crate::deps::erly_erldist::NodeDownReason> {
    events.iter().rev().find_map(|e| match e {
        DistEvent::Closed { reason } => Some(reason.clone()),
        _ => None,
    })
}

/// Whether a `{badrpc, Reason}` reason is OTP's `badarg` exception,
/// structurally: the bare atom, `{'EXIT', badarg}` or
/// `{'EXIT', {badarg, Stack}}`, the shapes `rpc:call/4` + `catch`
/// produce. A `badarg` atom deeper inside the term (e.g. as a module
/// name in an `undef` stacktrace) does not match.
fn is_badarg_badrpc_reason(reason: &Term) -> bool {
    match reason {
        Term::Atom(a) => a.as_str() == "badarg",
        Term::Tuple(elems) => match elems.as_slice() {
            [Term::Atom(exit), Term::Atom(a)] => exit.as_str() == "EXIT" && a.as_str() == "badarg",
            // Structured remote-exit shape: {'EXIT', {Reason, Stack}}. The
            // inner tuple is a reason/stack pair; anything with a different
            // arity is not the documented form, even when its first element
            // happens to be the `badarg` atom.
            [Term::Atom(exit), Term::Tuple(inner_elems)] => {
                exit.as_str() == "EXIT"
                    && inner_elems.len() == 2
                    && matches!(
                        inner_elems.first(),
                        Some(Term::Atom(a)) if a.as_str() == "badarg"
                    )
            }
            _ => false,
        },
        _ => false,
    }
}

fn companion_atom() -> erly_symbols::Atom {
    erly_symbols::Atom::known("erly_companion")
}

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod fanout;
#[cfg(feature = "tokio")]
pub mod tokio;
