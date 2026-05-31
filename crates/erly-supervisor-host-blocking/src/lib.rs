//! Blocking-runtime bridge for `erly-supervisor-host-core`.
//!
//! `erly-supervisor-host-blocking` is a thin convenience layer that wires
//! [`erly_supervisor_host_core::SupervisorHost`] onto `erly-node-blocking`'s
//! [`Node`]. It re-exports the core types you need
//! to operate the host and adds:
//!
//! - A user-facing [`ChildSpec<S>`] that bundles the metadata-only core spec
//!   with a sync `start_fn` closure over `&mut S` (`S: NodeSubstrate`).
//! - A [`SupervisorHost<S>`] wrapper that stores the user closures alongside
//!   the core state machine and drains the core's pending-start queue by
//!   invoking the right closure for each restart.
//! - For the concrete `S = Node`: synchronous shutdown ergonomics
//!   ([`terminate_child`](SupervisorHost::terminate_child) /
//!   [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) /
//!   `drive_pending`), owning the `Mailbox::recv` wait + the shutdown deadline
//!   clock so blocking consumers see `terminate_child` return only once the
//!   child is dead.
//!
//! BYO-substrate consumers (DREAM) link [`erly_supervisor_host_core`] directly
//! instead.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use std::sync::Arc;
//! use std::time::Duration;
//! use erly_supervisor_host_blocking::{
//!     SupervisorHost, RestartStrategy, ChildSpec, ChildType, Shutdown, Modules, RestartType,
//! };
//!
//! let mut node = Node::start(config)?;
//! let mut sup = SupervisorHost::with_substrate(
//!     &mut node, RestartStrategy::OneForOne, 5, 5,
//! )?;
//!
//! sup.start_child(&mut node, ChildSpec {
//!     id: atom("my_worker"),
//!     start_fn: Arc::new(|node| {
//!         let (pid, _mb) = node.spawn_local_named(atom("my_worker"), opts)?;
//!         Ok(pid)
//!     }),
//!     restart_type: RestartType::Permanent,
//!     shutdown: Shutdown::Timeout(5_000),
//!     child_type: ChildType::Worker,
//!     modules: Modules::Dynamic,
//!     significant: false,
//! })?;
//!
//! loop {
//!     let _ = node.poll(Duration::from_millis(10));
//!     while let Ok(Some(ev)) = sup.mailbox().try_recv() {
//!         sup.handle_mailbox_event(ev, &mut node)?;
//!     }
//!     if sup.has_pending_retries() {
//!         sup.drive_retries(&mut node)?;
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-supervisor-host-core` (8) and
//! `erly-node-blocking` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_node_blocking::{MailboxError, MailboxEvent, Node, NodeError};
use erly_node_substrate::{NodeSubstrate, SubstrateEvent};
use erly_supervisor_host_core::killed_term;
use erly_symbols::{Atom, Pid, Ref};

pub use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildStatus, ChildType, Modules, PendingAwait, RestartStrategy,
    RestartType, Shutdown, SupervisorEvent, SupervisorHostError, WhichChild,
};

/// Shorthand for the crate error specialised to a substrate's error type.
type SubErr<S> = SupervisorHostError<<S as NodeSubstrate>::Error>;

/// The user-facing start closure: `Arc<dyn Fn(&mut S) -> Result<Pid, _>>`.
///
/// Generic over the substrate `S` (`NodeSubstrate`, ADR 0034): the closure
/// spawns the child on whatever substrate hosts the supervisor (the blocking
/// `Node`, the spike's `StubSubstrate`, or any other foreign substrate). Aliased
/// to satisfy `clippy::type_complexity`.
pub type StartFn<S> = Arc<
    dyn Fn(&mut S) -> Result<Pid, SupervisorHostError<<S as NodeSubstrate>::Error>>
        + Send
        + Sync
        + 'static,
>;

/// User-facing child specification: metadata + a sync `start_fn` closure.
///
/// Mirrors OTP `supervisor:child_spec()`. The metadata fields are forwarded
/// verbatim into [`erly_supervisor_host_core::ChildSpec`]; the closure is held
/// in the bridge's starter map and invoked whenever the core asks for a
/// (re-)start.
pub struct ChildSpec<S: NodeSubstrate> {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// Function that starts (or re-starts) the child process.
    pub start_fn: StartFn<S>,

    /// When the child should be restarted.
    pub restart_type: RestartType,

    /// How the child is terminated (exit signal and escalation behaviour).
    pub shutdown: Shutdown,

    /// Whether the child is a worker or a nested supervisor.
    pub child_type: ChildType,

    /// The modules the child uses; surfaced in `which_children`.
    pub modules: Modules,

    /// Whether this child is *significant* for the supervisor's
    /// [`AutoShutdown`] policy (OTP 24+'s `significant` child-spec flag).
    pub significant: bool,
}

impl<S: NodeSubstrate> std::fmt::Debug for ChildSpec<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("restart_type", &self.restart_type)
            .field("shutdown", &self.shutdown)
            .field("child_type", &self.child_type)
            .field("modules", &self.modules)
            .field("significant", &self.significant)
            .field("start_fn", &"<Arc<dyn Fn>>")
            .finish()
    }
}

impl<S: NodeSubstrate> ChildSpec<S> {
    fn to_core(&self) -> erly_supervisor_host_core::ChildSpec {
        erly_supervisor_host_core::ChildSpec {
            id: self.id.clone(),
            restart_type: self.restart_type,
            shutdown: self.shutdown,
            child_type: self.child_type,
            modules: self.modules.clone(),
            significant: self.significant,
        }
    }
}

/// A local supervisor tree hosted by a [`NodeSubstrate`].
///
/// Wraps [`erly_supervisor_host_core::SupervisorHost<S::Mailbox>`] with the
/// user-facing closure-bearing [`ChildSpec<S>`]. The wrapper stores each
/// child's `start_fn` in a starter map keyed by spec id; for
/// [`RestartStrategy::SimpleOneForOne`] the shared dynamic spec's starter is
/// held separately (the OTP shared-spec semantics: every dynamic child uses
/// the same starter).
///
/// For `S = Node`, the wrapper additionally provides the synchronous shutdown
/// ergonomics ([`terminate_child`](Self::terminate_child) /
/// [`handle_mailbox_event`](Self::handle_mailbox_event)) that own the
/// `Mailbox::recv` wait + escalation clock.
pub struct SupervisorHost<S: NodeSubstrate> {
    core: erly_supervisor_host_core::SupervisorHost<S::Mailbox>,
    /// Starter closures keyed by spec id. For named children (every strategy
    /// except `SimpleOneForOne`).
    starters: HashMap<Atom, StartFn<S>>,
    /// The shared dynamic spec's starter under `SimpleOneForOne`. Set on the
    /// first `start_dynamic_child` call (OTP keeps a single shared child-spec
    /// record for all dynamic children).
    dynamic_starter: Option<StartFn<S>>,
}

impl<S: NodeSubstrate> SupervisorHost<S> {
    /// Create a new `SupervisorHost` over `substrate`. See
    /// [`erly_supervisor_host_core::SupervisorHost::with_substrate`].
    pub fn with_substrate(
        substrate: &mut S,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SubErr<S>> {
        Ok(Self {
            core: erly_supervisor_host_core::SupervisorHost::with_substrate(
                substrate,
                strategy,
                max_restarts,
                max_seconds,
            )?,
            starters: HashMap::new(),
            dynamic_starter: None,
        })
    }

    /// Set the automatic-shutdown policy. See
    /// [`erly_supervisor_host_core::SupervisorHost::set_auto_shutdown`].
    pub fn set_auto_shutdown(&mut self, policy: AutoShutdown) -> Result<(), SubErr<S>> {
        self.core.set_auto_shutdown(policy)
    }

    /// The supervisor's own local pid.
    pub fn self_pid(&self) -> &Pid {
        self.core.self_pid()
    }

    /// The supervisor's own mailbox.
    pub fn mailbox(&mut self) -> &mut S::Mailbox {
        self.core.mailbox()
    }

    /// Drain accumulated observability events.
    pub fn take_events(&mut self) -> Vec<SupervisorEvent> {
        self.core.take_events()
    }

    /// `which_children` snapshot.
    pub fn which_children(&self) -> Vec<WhichChild> {
        self.core.which_children()
    }

    /// `count_children` snapshot.
    pub fn count_children(&self) -> ChildCounts {
        self.core.count_children()
    }

    /// Whether a child-termination sequence is currently in flight.
    pub fn has_pending_termination(&self) -> bool {
        self.core.has_pending_termination()
    }

    /// The currently-awaited child, if any.
    pub fn pending_await(&self) -> Option<PendingAwait> {
        self.core.pending_await()
    }

    /// Whether any child is in the `restarting` state.
    pub fn has_pending_retries(&self) -> bool {
        self.core.has_pending_retries()
    }

    /// Escalate the in-flight child's shutdown to an untrappable `kill`.
    pub fn escalate_in_flight(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        self.core.escalate_in_flight(substrate)
    }

    /// Add a child to the supervisor and start it immediately.
    pub fn start_child(&mut self, substrate: &mut S, spec: ChildSpec<S>) -> Result<Pid, SubErr<S>> {
        let core_spec = spec.to_core();
        self.core.validate_for_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let pid = invoke_starter::<S>(&start_fn, substrate, &id)?;
        self.starters.insert(id, start_fn);
        self.core
            .register_started_child(substrate, core_spec, pid.clone())?;
        self.drain_pending_starts(substrate)?;
        Ok(pid)
    }

    /// Add a dynamic child to a `SimpleOneForOne` supervisor.
    pub fn start_dynamic_child(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec<S>,
    ) -> Result<Pid, SubErr<S>> {
        let core_spec = spec.to_core();
        self.core.validate_for_dynamic_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let pid = invoke_starter::<S>(&start_fn, substrate, &id)?;
        // OTP keeps a single shared child-spec record for all
        // simple_one_for_one children; the starter is the same closure each
        // call. Store on the first call (subsequent calls overwrite with the
        // same logical closure; storing per-id would risk drift if the
        // consumer passes a slightly different closure each time).
        self.dynamic_starter = Some(start_fn);
        self.core
            .register_dynamic_started_child(substrate, core_spec, pid.clone())?;
        self.drain_pending_starts(substrate)?;
        Ok(pid)
    }

    /// Request termination of a child by id. Returns once the exit signal has
    /// been sent (NOT once the child is dead); use the `Node`-specific
    /// [`terminate_child`](Self::terminate_child) for the synchronous variant.
    pub fn request_terminate_child(
        &mut self,
        substrate: &mut S,
        id: &Atom,
    ) -> Result<(), SubErr<S>> {
        self.core.request_terminate_child(substrate, id)?;
        // request_terminate_child can run a completion (RemoveEntry) but never
        // queues starts -- only group restarts do that.
        self.drain_pending_starts(substrate)
    }

    /// Process one driver-fed [`SubstrateEvent`].
    pub fn handle_event(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>> {
        self.core.handle_event(substrate, event)?;
        self.drain_pending_starts(substrate)
    }

    /// Drain the next buffered re-dispatch event (FIFO).
    pub fn next_buffered(&mut self) -> Option<SubstrateEvent> {
        self.core.next_buffered()
    }

    /// Retry deferred (re-)starts of every `restarting` child.
    pub fn drive_retries(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        self.core.drive_retries(substrate)?;
        self.drain_pending_starts(substrate)
    }

    /// Drain core's pending-start queue, invoking each starter and feeding the
    /// pid result back. Called after every core operation that might queue
    /// starts (`handle_event`, `drive_retries`, the post-register completion
    /// path on initial start_child).
    fn drain_pending_starts(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        while let Some(idx) = self.core.next_pending_start() {
            let id = self.core.spec_at(idx).id.clone();
            let starter = self.lookup_starter(&id);
            // The closure has its own error path; we wrap into ChildStartFailed
            // inside invoke_starter so the event the core emits carries the
            // typed source consistently.
            let result = starter
                .map(|s| invoke_starter::<S>(&s, substrate, &id))
                .unwrap_or_else(|| panic!("no starter for restart of child '{id}'"));
            self.core.apply_start_result(substrate, idx, result)?;
        }
        Ok(())
    }

    /// Resolve the starter closure to use for a given child id.
    ///
    /// For `SimpleOneForOne`, every dynamic child shares the single starter
    /// stashed at `start_dynamic_child` time; for the other strategies, the
    /// starter is keyed by spec id.
    fn lookup_starter(&self, id: &Atom) -> Option<StartFn<S>> {
        if self.core.strategy() == RestartStrategy::SimpleOneForOne {
            self.dynamic_starter.clone()
        } else {
            self.starters.get(id).cloned()
        }
    }
}

/// Invoke a starter closure and wrap any error as `ChildStartFailed`,
/// preserving the typed substrate-error source.
fn invoke_starter<S: NodeSubstrate>(
    start_fn: &StartFn<S>,
    substrate: &mut S,
    id: &Atom,
) -> Result<Pid, SubErr<S>> {
    start_fn(substrate).map_err(|e| SupervisorHostError::ChildStartFailed {
        id: id.clone(),
        source: Box::new(e),
    })
}

// ---------------------------------------------------------------------------
// Concrete blocking driver (the `run_drive_loop` analogue, ADR 0034).
// ---------------------------------------------------------------------------

/// How long the blocking driver blocks per `recv` slice while awaiting a DOWN
/// with no bounded deadline (brutal_kill / infinity, or after escalation).
const DRIVE_SLICE: Duration = Duration::from_millis(50);

impl SupervisorHost<Node> {
    /// Synchronously terminate a child by id, returning once the child is dead
    /// and its entry removed.
    pub fn terminate_child(
        &mut self,
        node: &mut Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError<NodeError>> {
        self.request_terminate_child(node, id)?;
        self.drive_pending(node)
    }

    /// Process a single concrete mailbox event, pumping any group-restart
    /// termination it triggers to completion.
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError<NodeError>> {
        self.handle_event(node, SubstrateEvent::from(event))?;
        self.drive_pending(node)
    }

    /// Pump the supervisor's own mailbox until no termination is in flight and
    /// no buffered events remain.
    fn drive_pending(&mut self, node: &mut Node) -> Result<(), SupervisorHostError<NodeError>> {
        let mut timing: Option<(Ref, Instant)> = None;
        loop {
            match self.pending_await() {
                Some(info) => {
                    let started = match &timing {
                        Some((r, t)) if *r == info.mon_ref => *t,
                        _ => {
                            let now = Instant::now();
                            timing = Some((info.mon_ref.clone(), now));
                            now
                        }
                    };
                    let recv_result = match info.shutdown {
                        Shutdown::Timeout(ms) if !info.escalated => {
                            let deadline = Duration::from_millis(ms);
                            let elapsed = started.elapsed();
                            if elapsed >= deadline {
                                self.escalate_in_flight(node)?;
                                continue;
                            }
                            self.mailbox().recv(deadline - elapsed)
                        }
                        _ => self.mailbox().recv(DRIVE_SLICE),
                    };
                    match recv_result {
                        Ok(Some(event)) => {
                            self.handle_event(node, SubstrateEvent::from(event))?;
                        }
                        Ok(None) => {
                            // Slice elapsed with no event; re-check the deadline.
                        }
                        Err(MailboxError::Killed { .. }) => {
                            // The supervisor's own subscription was torn down;
                            // synthesise the awaited DOWN as `killed` so the
                            // sequence completes rather than spinning forever.
                            let down = SubstrateEvent::MonitorDown {
                                ref_: info.mon_ref.clone(),
                                target: Term::Pid(info.pid.clone()),
                                reason: killed_term(),
                            };
                            self.handle_event(node, down)?;
                        }
                    }
                }
                None => match self.next_buffered() {
                    Some(event) => {
                        self.handle_event(node, event)?;
                    }
                    None => break,
                },
            }
        }
        Ok(())
    }
}
