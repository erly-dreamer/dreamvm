//! Mutating BIF-wrapper toolkit for remote OTP cluster state changes.
//!
//! The mutating sibling of `erly-cluster`. Where `erly-cluster` provides
//! read-only introspection, this crate covers verbs that change remote-peer
//! state: exit signals, process suspension, code purge, application lifecycle,
//! name registration, and per-process flag writes.
//!
//! ## Sans-io contract
//!
//! Every submodule entry point returns a
//! `(PendingId, DistMessage, ReplyParser<T>)` triple:
//!
//! 1. Call the verb to get the triple.
//! 2. Send the `DistMessage` over your connection.
//! 3. Poll until `Rpc::poll(pending_id)` is `Ready(reply)`.
//! 4. Hand the `reply` to `ReplyParser::parse` to get the typed result.
//!
//! The `MutateSession` ergonomics layer collapses these four steps into
//! one call for the synchronous case.
//!
//! ## Submodules
//!
//! - [`process`]: exit signals, process suspension/resumption.
//! - [`code`]: code purge and soft purge (delegates to `erly-code`).
//! - [`app`]: application lifecycle (start, stop, ensure_started).
//! - [`name`]: process name registration.
//! - [`flag`]: process flag mutations.
//! - [`supervisor`]: supervisor child management (delegates to `erly-supervisor`).
//!
//! See `docs/crates/erly-cluster-mutate.md` for full scope, performance
//! budget, test strategy, and design decisions.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parsers;

pub mod app;
pub mod code;
pub mod flag;
pub mod name;
pub mod process;
pub mod supervisor;

pub use error::{MutateError, ReplyParseError, SessionError, TermDescription};

pub use erly_erldist::{DistEvent, DistMessage};
pub use erly_rpc::{PendingId, Status};

// ---------------------------------------------------------------------------
// ReplyParser<T>
// ---------------------------------------------------------------------------

/// A one-shot parser that converts a raw ETF `Term` into a typed value.
///
/// Returned as part of the `(PendingId, DistMessage, ReplyParser<T>)` triple
/// by every submodule verb. Call [`ReplyParser::parse`] with the `Term`
/// retrieved from `Rpc::poll` to get the typed result.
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
// Adapter trait re-export
// ---------------------------------------------------------------------------

/// The transport adapter trait, re-exported from `erly-erldist`.
///
/// The canonical `impl Adapter for DistConnection` lives in
/// `erly-erldist-blocking`; consumers wanting the blocking shape add that
/// crate as their own dep. This crate stays runtime-agnostic.
pub use erly_erldist::Adapter;

// ---------------------------------------------------------------------------
// MutateSession
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant};

use erly_erldist::NodeDownReason;
use erly_rpc::Rpc;

/// Ergonomics layer that collapses the (build, send, poll, parse) dance
/// into a single method call.
///
/// A `MutateSession` borrows both the `Rpc` state machine and the transport
/// adapter. Each method drives the full round trip: builds the request,
/// sends it, polls until a reply arrives (or the timeout fires), and parses
/// the reply.
///
/// Tools that need to multiplex non-RPC work with RPC calls should use the
/// bare submodule APIs and drive the round trip themselves.
pub struct MutateSession<'a, A> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
}

impl<'a, A: Adapter> MutateSession<'a, A> {
    /// Create a new `MutateSession` borrowing the RPC state machine and adapter.
    pub fn new(rpc: &'a mut Rpc, adapter: &'a mut A) -> Self {
        MutateSession { rpc, adapter }
    }

    /// Drive one RPC round trip.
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

    fn drive_with_deadline<T>(
        &mut self,
        pending_id: PendingId,
        msg: DistMessage,
        parser: ReplyParser<T>,
        deadline: Instant,
    ) -> Result<T, SessionError<A::Error>> {
        if let Some(reason) = self.rpc.close_reason().cloned() {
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
                    // badrpc check at the session level for uniform error surface.
                    if let Some(reason) = erly_rpc::is_badrpc(&reply) {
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
    // process submodule methods
    // -------------------------------------------------------------------

    /// Call `erlang:exit/2` on the remote peer.
    pub fn exit(
        &mut self,
        pid: erly_symbols::Pid,
        reason: erly_etf::Term,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            process::exit(self.rpc, pid, reason).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:exit/3` (OTP 28+) on the remote peer.
    pub fn exit_opts(
        &mut self,
        pid: erly_symbols::Pid,
        reason: erly_etf::Term,
        opts: process::ExitOpts,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            process::exit_opts(self.rpc, pid, reason, opts).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:suspend_process/1`.
    pub fn suspend(
        &mut self,
        pid: erly_symbols::Pid,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) = process::suspend(self.rpc, pid).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:suspend_process/2`.
    ///
    /// Returns [`process::SuspendResult`] so callers can distinguish the
    /// `unless_suspending` no-op (`false`) from a successful increment
    /// (`true`); see `erts/preloaded/src/erlang.erl:6361`.
    pub fn suspend_opts(
        &mut self,
        pid: erly_symbols::Pid,
        opts: process::SuspendOpts,
        timeout: Duration,
    ) -> Result<process::SuspendResult, SessionError<A::Error>> {
        let (id, msg, parser) =
            process::suspend_opts(self.rpc, pid, opts).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:resume_process/1`.
    pub fn resume(
        &mut self,
        pid: erly_symbols::Pid,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) = process::resume(self.rpc, pid).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // code submodule methods
    // -------------------------------------------------------------------

    /// Call `code:purge/1`.
    pub fn purge(
        &mut self,
        module: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<code::PurgeResult, SessionError<A::Error>> {
        let (id, msg, parser) = code::purge(self.rpc, module).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `code:soft_purge/1`.
    pub fn soft_purge(
        &mut self,
        module: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<code::SoftPurgeResult, SessionError<A::Error>> {
        let (id, msg, parser) = code::soft_purge(self.rpc, module).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // app submodule methods
    // -------------------------------------------------------------------

    /// Call `application:start/1`.
    pub fn start_app(
        &mut self,
        app_name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<app::AppStartResult, SessionError<A::Error>> {
        let (id, msg, parser) = app::start(self.rpc, app_name).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application:start/2` with an explicit start type.
    pub fn start_app_typed(
        &mut self,
        app_name: erly_symbols::Atom,
        start_type: app::AppStartType,
        timeout: Duration,
    ) -> Result<app::AppStartResult, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::start_typed(self.rpc, app_name, start_type).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application:ensure_started/1`.
    pub fn ensure_started_app(
        &mut self,
        app_name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<app::AppStartResult, SessionError<A::Error>> {
        let (id, msg, parser) =
            app::ensure_started(self.rpc, app_name).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application:ensure_started/2` with an explicit start type.
    pub fn ensure_started_app_typed(
        &mut self,
        app_name: erly_symbols::Atom,
        start_type: app::AppStartType,
        timeout: Duration,
    ) -> Result<app::AppStartResult, SessionError<A::Error>> {
        let (id, msg, parser) = app::ensure_started_typed(self.rpc, app_name, start_type)
            .map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `application:stop/1`.
    pub fn stop_app(
        &mut self,
        app_name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<app::AppStopResult, SessionError<A::Error>> {
        let (id, msg, parser) = app::stop(self.rpc, app_name).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // name submodule methods
    // -------------------------------------------------------------------

    /// Call `erlang:register/2`.
    pub fn register(
        &mut self,
        reg_name: erly_symbols::Atom,
        pid: erly_symbols::Pid,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            name::register(self.rpc, reg_name, pid).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:unregister/1`.
    pub fn unregister(
        &mut self,
        reg_name: erly_symbols::Atom,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            name::unregister(self.rpc, reg_name).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // flag submodule methods
    // -------------------------------------------------------------------

    /// Call `erlang:process_flag/2` (self-target via RPC).
    pub fn set_flag(
        &mut self,
        flag: flag::ProcessFlag,
        timeout: Duration,
    ) -> Result<flag::ProcessFlag, SessionError<A::Error>> {
        let (id, msg, parser) = flag::set_flag(self.rpc, flag).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `erlang:process_flag/3` (`Pid, save_calls, N`).
    pub fn set_save_calls(
        &mut self,
        pid: erly_symbols::Pid,
        n: u32,
        timeout: Duration,
    ) -> Result<u32, SessionError<A::Error>> {
        let (id, msg, parser) =
            flag::set_save_calls(self.rpc, pid, n).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    // -------------------------------------------------------------------
    // supervisor submodule methods
    // -------------------------------------------------------------------

    /// Call `supervisor:start_child/2`.
    pub fn start_child(
        &mut self,
        sup: supervisor::SupervisorRef,
        spec_or_args: erly_etf::Term,
        timeout: Duration,
    ) -> Result<supervisor::StartChildResult, SessionError<A::Error>> {
        let (id, msg, parser) =
            supervisor::start_child(self.rpc, sup, spec_or_args).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `supervisor:restart_child/2`.
    pub fn restart_child(
        &mut self,
        sup: supervisor::SupervisorRef,
        child_id: erly_etf::Term,
        timeout: Duration,
    ) -> Result<supervisor::RestartChildOk, SessionError<A::Error>> {
        let (id, msg, parser) =
            supervisor::restart_child(self.rpc, sup, child_id).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `supervisor:terminate_child/2`.
    pub fn terminate_child(
        &mut self,
        sup: supervisor::SupervisorRef,
        child_id: erly_etf::Term,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            supervisor::terminate_child(self.rpc, sup, child_id).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }

    /// Call `supervisor:delete_child/2`.
    pub fn delete_child(
        &mut self,
        sup: supervisor::SupervisorRef,
        child_id: erly_etf::Term,
        timeout: Duration,
    ) -> Result<(), SessionError<A::Error>> {
        let (id, msg, parser) =
            supervisor::delete_child(self.rpc, sup, child_id).map_err(SessionError::Mutate)?;
        self.drive(id, msg, parser, timeout)
    }
}

// ---------------------------------------------------------------------------
// Utilities
// ---------------------------------------------------------------------------

fn observe_close_reason(events: &[DistEvent]) -> Option<NodeDownReason> {
    events.iter().rev().find_map(|e| match e {
        DistEvent::Closed { reason } => Some(reason.clone()),
        _ => None,
    })
}
