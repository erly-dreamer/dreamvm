//! Blocking-runtime drive loop for the substrate-generic supervisor host.
//!
//! Wires [`erly_supervisor_host_core::SupervisorHost`] onto
//! [`erly_node_blocking::Node`] so a Rust-side BEAM node can run an OTP
//! supervisor tree under blocking I/O. The supervisor state machine, restart
//! strategies, and child tracking live in the core crate; this bridge adds:
//!
//! - A user-facing [`ChildSpec<S>`] that pairs the metadata-only core spec
//!   with a synchronous `start_fn` closure over `&mut S`.
//! - A [`SupervisorHost<S>`] wrapper that stores the user closures next to
//!   the core state machine and drains the core's pending-start queue by
//!   invoking the right closure for each (re-)start.
//! - For the concrete `S = Node`, synchronous shutdown ergonomics
//!   ([`terminate_child`](SupervisorHost::terminate_child) and
//!   [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event)) that own
//!   the `Mailbox::recv` wait and the shutdown deadline clock, so a blocking
//!   caller sees `terminate_child` return only once the child is dead.
//!
//! Bring-your-own-substrate callers link
//! [`erly_supervisor_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a blocking [`Node`], register children with
//! [`SupervisorHost::start_child`], then drain mailbox and peer-lifecycle
//! events from your poll loop.
//!
//! ```ignore
//! use std::sync::Arc;
//! use std::time::Duration;
//! use erly_symbols::Atom;
//! use erly_supervisor_host_blocking::{
//!     SupervisorHost, RestartStrategy, ChildSpec, ChildType, Shutdown,
//!     Modules, RestartType, StartOutcome, handle_node_event,
//! };
//!
//! let mut node = Node::start(config)?;
//! let mut sup = SupervisorHost::with_substrate(
//!     &mut node, RestartStrategy::OneForOne, 5, 5,
//! )?;
//!
//! sup.start_child(&mut node, ChildSpec {
//!     id: Atom::known("my_worker"),
//!     start_fn: Arc::new(|node| {
//!         let (pid, _mb) = node.spawn_local_named(Atom::known("my_worker"), opts)?;
//!         Ok(StartOutcome::Started(pid))
//!     }),
//!     restart_type: RestartType::Permanent,
//!     shutdown: Shutdown::Timeout(5_000),
//!     child_type: ChildType::Worker,
//!     modules: Modules::Dynamic,
//!     significant: false,
//! })?;
//!
//! loop {
//!     // Peer connect/disconnect arrives via poll()'s NodeEvent stream.
//!     for ev in node.poll(Duration::from_millis(10)) {
//!         handle_node_event(&mut sup, &mut node, ev)?;
//!     }
//!     while let Ok(Some(ev)) = sup.mailbox().try_recv() {
//!         sup.handle_mailbox_event(ev, &mut node)?;
//!     }
//!     if sup.has_pending_retries() {
//!         sup.drive_retries(&mut node)?;
//!     }
//! }
//! ```
//!
//! ## Background
//!
//! An OTP supervisor is a process that starts, monitors, and restarts child
//! processes according to a restart strategy; [`erly_supervisor_host_core`]
//! implements that state machine and explains the concept. This bridge
//! exists because the closure that starts each child has a runtime-shaped
//! signature (synchronous here, asynchronous under tokio), so it cannot live
//! in the runtime-neutral core. The bridge stores those closures and drives
//! the core's pending-start queue, and for the blocking `Node` it pumps
//! shutdown to completion so a caller does not have to.
//!
//! ## Main types
//!
//! - [`SupervisorHost<S>`] - the host handle. Construct via
//!   [`with_substrate`](SupervisorHost::with_substrate) for the named
//!   strategies, or
//!   [`with_substrate_dynamic`](SupervisorHost::with_substrate_dynamic) for
//!   `SimpleOneForOne`.
//! - [`ChildSpec<S>`] - child specification plus start closure.
//! - [`handle_node_event`] - feeds peer lifecycle from [`Node::poll`] into
//!   the host.
//! - For `S = Node`, [`SupervisorHost::terminate_child`] and
//!   [`SupervisorHost::handle_mailbox_event`] run termination to completion
//!   synchronously.
//!
//! ## Related crates
//!
//! - `erly-supervisor-host-core` - the substrate-generic supervisor state
//!   machine this bridge drives.
//! - `erly-supervisor-host-tokio` - asynchronous sibling over
//!   `erly-node-tokio`.
//! - `erly-supervisor` - client-side codec for querying a remote node's
//!   supervisor.
//! - `erly-node-blocking` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Blocking. Depends on `erly-node-blocking` for the concrete substrate and
//! `erly-supervisor-host-core` for the state machine. The crate is
//! `forbid(unsafe_code)`. For an asynchronous drive loop, use the `-tokio`
//! sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_node_blocking::{MailboxError, node_down_reason_term};
use erly_supervisor_host_core::killed_term;

pub use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildStatus, ChildType, Modules, PendingAwait, RestartStrategy,
    RestartType, Shutdown, StartError, StartOutcome, SupervisorEvent, SupervisorHostError, Term,
    WhichChild,
};

// Types this crate's public surface hands back or demands, re-exported so a
// consumer needs no direct dependency on the crate that defines them.
// `Node` is the concrete substrate the shutdown-ergonomics methods are
// specialised to, and `MailboxEvent` / `NodeEvent` / `NodeError` are what the
// caller's poll loop feeds in and gets back out.
pub use erly_node_blocking::{MailboxEvent, Node, NodeError, NodeEvent};
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

/// Shorthand for the crate error specialised to a substrate's error type.
type SubErr<S> = SupervisorHostError<<S as NodeSubstrate>::Error>;

/// The user-facing start closure:
/// `Arc<dyn Fn(&mut S) -> Result<StartOutcome, StartError>>`.
///
/// Generic over the substrate `S` ([`NodeSubstrate`]): the closure spawns the
/// child on whatever substrate hosts the supervisor (the blocking [`Node`], a
/// test double, or any other foreign substrate).
///
/// Return [`StartOutcome::Started`] when the child started successfully,
/// or [`StartOutcome::Ignored`] when the child should be skipped without
/// treating it as a failure (OTP's `ignore` return: spec retained for
/// non-temporary children).
///
/// The pid in [`StartOutcome::Started`] must be one the substrate recognises
/// as a process -- allocate *and* `subscribe` it, or give it a link or
/// monitor. The supervisor monitors the pid on registration, and a node with
/// no trace of it answers with an immediate `noproc` DOWN, which reads as a
/// child that died at once. See [`StartOutcome::Started`] for the detail.
pub type StartFn<S> =
    Arc<dyn Fn(&mut S) -> Result<StartOutcome, StartError> + Send + Sync + 'static>;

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
        // Render the closure as the pointer to its Arc allocation so two
        // ChildSpecs sharing one start closure render identically and
        // distinct closures render distinctly -- enough signal for
        // postmortem inspection without exposing the closure's type.
        let start_fn_ptr = Arc::as_ptr(&self.start_fn) as *const ();
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("restart_type", &self.restart_type)
            .field("shutdown", &self.shutdown)
            .field("child_type", &self.child_type)
            .field("modules", &self.modules)
            .field("significant", &self.significant)
            .field("start_fn", &format_args!("Arc<dyn Fn> at {start_fn_ptr:p}"))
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
/// [`RestartStrategy::SimpleOneForOne`] the **shared** dynamic spec is set
/// once at construction via [`with_substrate_dynamic`](Self::with_substrate_dynamic)
/// and used for every [`start_dynamic_child`](Self::start_dynamic_child) call
/// (OTP keeps a single shared child spec for all dynamic children).
///
/// For `S = Node`, the wrapper additionally provides the synchronous shutdown
/// ergonomics ([`terminate_child`](Self::terminate_child) and
/// [`handle_mailbox_event`](Self::handle_mailbox_event)) that own the
/// `Mailbox::recv` wait and escalation clock.
pub struct SupervisorHost<S: NodeSubstrate> {
    core: erly_supervisor_host_core::SupervisorHost<S::Mailbox>,
    /// Starter closures keyed by spec id. For named children (every strategy
    /// except `SimpleOneForOne`).
    starters: HashMap<Atom, StartFn<S>>,
    /// The shared dynamic spec + starter under `SimpleOneForOne`. Set
    /// **once** at construction via
    /// [`with_substrate_dynamic`](Self::with_substrate_dynamic); each
    /// [`start_dynamic_child`](Self::start_dynamic_child) call spawns a new
    /// instance using the same metadata + closure (OTP shared-spec
    /// semantics). `None` for non-`SimpleOneForOne` supervisors.
    dynamic_spec: Option<(erly_supervisor_host_core::ChildSpec, StartFn<S>)>,
}

impl<S: NodeSubstrate> SupervisorHost<S> {
    /// Create a new `SupervisorHost` over `substrate`.
    ///
    /// Use this for `OneForOne` / `OneForAll` / `RestForOne` strategies.
    /// For `SimpleOneForOne`, use
    /// [`with_substrate_dynamic`](Self::with_substrate_dynamic) instead --
    /// that strategy needs a shared spec set at construction.
    ///
    /// Returns [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] if
    /// `strategy` is `SimpleOneForOne`: every dynamic child shares one spec,
    /// and storing per-call specs would let one child's restart silently use
    /// another's closure.
    pub fn with_substrate(
        substrate: &mut S,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SubErr<S>> {
        if strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        Ok(Self {
            core: erly_supervisor_host_core::SupervisorHost::with_substrate(
                substrate,
                strategy,
                max_restarts,
                max_seconds,
            )?,
            starters: HashMap::new(),
            dynamic_spec: None,
        })
    }

    /// Create a new `SimpleOneForOne` `SupervisorHost`, stashing the shared
    /// child spec used for every dynamic child.
    ///
    /// OTP `simple_one_for_one` keeps a single shared child spec set at
    /// supervisor init; each dynamic child instance is spawned from that one
    /// spec, and on restart OTP reuses it for the failed child. This
    /// constructor mirrors that: `shared_spec` is the one-and-only child
    /// template, and every
    /// [`start_dynamic_child`](Self::start_dynamic_child) call spawns a new
    /// instance via the shared `start_fn`. For per-instance differentiation,
    /// encode it via the closure's captured state (e.g.
    /// `Arc<AtomicU64>` for a counter).
    pub fn with_substrate_dynamic(
        substrate: &mut S,
        max_restarts: u32,
        max_seconds: u64,
        shared_spec: ChildSpec<S>,
    ) -> Result<Self, SubErr<S>> {
        let core = erly_supervisor_host_core::SupervisorHost::with_substrate(
            substrate,
            RestartStrategy::SimpleOneForOne,
            max_restarts,
            max_seconds,
        )?;
        // Validate the shared spec's significant/auto_shutdown combination
        // up front (we cannot defer to per-call validate because by then we
        // would already have queued starts).
        let core_spec = shared_spec.to_core();
        core.validate_for_dynamic_start(&core_spec)?;
        Ok(Self {
            core,
            starters: HashMap::new(),
            dynamic_spec: Some((core_spec, shared_spec.start_fn)),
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
    ///
    /// # Returns
    ///
    /// - `Ok(Some(pid))` when the child started successfully.
    /// - `Ok(None)` when the start function returned
    ///   [`StartOutcome::Ignored`] and the child spec was retained (or dropped
    ///   if the child is `Temporary`).
    /// - `Err(_)` for one of:
    ///   - spec validation failure (duplicate id, `SimpleOneForOne` rejected,
    ///     significant/auto_shutdown misuse, etc.; see core's
    ///     `validate_for_start`);
    ///   - the user's start closure errored (surfaced as
    ///     [`SupervisorHostError::ChildStartFailed`] with the typed source
    ///     preserved);
    ///   - `register_started_child` failure on a foreign substrate whose
    ///     `monitor` is fallible (the shipped `erly-node-blocking` `Node` is
    ///     infallible here);
    ///   - a deferred-start drained off the back of this call errored (group
    ///     restart, queued retry).
    ///
    /// On a `register_started_child` failure the bridge calls
    /// `substrate.terminate_local(&pid)` to tear down the just-spawned pid;
    /// **any side effects the `start_fn` closure performed beyond
    /// `substrate.spawn_local` are NOT undone** (e.g. a `std::thread::spawn`
    /// the closure started, an external-service registration, a sender
    /// added to a global channel). Best-effort cleanup. Reachable only for
    /// foreign substrates whose `monitor` can fail; the shipped
    /// `erly-node-blocking` `Node` is infallible here.
    pub fn start_child(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec<S>,
    ) -> Result<Option<Pid>, SubErr<S>> {
        let core_spec = spec.to_core();
        self.core.validate_for_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let outcome = invoke_starter::<S>(&start_fn, substrate, &id)?;
        match outcome {
            StartOutcome::Started(pid) => {
                // Register with core BEFORE stashing the starter so a
                // failure does not leave a stale starter entry. On
                // `register_started_child` failure (substrate.monitor
                // errored -- foreign-substrate only, the shipped nodes are
                // infallible), terminate the just-spawned pid so it does
                // not linger as a substrate-side orphan; the user never
                // sees it (start_child returns the error, no pid).
                if let Err(e) = self
                    .core
                    .register_started_child(substrate, core_spec, pid.clone())
                {
                    // Best-effort cleanup: terminate the just-spawned pid so it
                    // does not linger as an orphan. `terminate_local` returns
                    // `()` for the shipped `erly-node-blocking` Node (infallible
                    // path), so the primary error `e` is always surfaced cleanly.
                    // For a foreign substrate whose `terminate_local` is fallible,
                    // any cleanup failure is silently absorbed here; the primary
                    // error takes precedence and the orphan risk is documented in
                    // the `start_child` doc comment above.
                    substrate.terminate_local(&pid);
                    return Err(e);
                }
                self.starters.insert(id, start_fn);
                self.drain_pending_starts(substrate)?;
                Ok(Some(pid))
            }
            StartOutcome::Ignored => {
                // OTP `handle_start_child` line 1395-1396: `{ok, undefined}`
                // when the child is temporary -> the State is unchanged (spec
                // not added). For non-temporary the spec is saved with
                // `pid=undefined`.
                self.core.register_ignored_child(substrate, core_spec)?;
                self.starters.insert(id, start_fn);
                self.drain_pending_starts(substrate)?;
                Ok(None)
            }
        }
    }

    /// Spawn a fresh dynamic child instance under a `SimpleOneForOne`
    /// supervisor.
    ///
    /// Uses the shared spec stashed at
    /// [`with_substrate_dynamic`](Self::with_substrate_dynamic) time;
    /// per-instance state must be encoded via the closure's captures (an
    /// `Arc<AtomicU64>` counter, an `Arc<Mutex<Args>>`, etc.). On restart,
    /// the same shared closure is re-invoked for the dead child.
    ///
    /// Returns [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] if
    /// this supervisor was constructed via
    /// [`with_substrate`](Self::with_substrate) (not `with_substrate_dynamic`),
    /// because no shared spec is stored.
    ///
    /// Returns `Ok(Some(pid))` on success, `Ok(None)` when the start function
    /// returned [`StartOutcome::Ignored`] (OTP's dynamic `{ok, undefined}`:
    /// in the `simple_one_for_one` case the child is not tracked). Returns an
    /// error if the start function failed or the supervisor was constructed
    /// without a shared spec.
    pub fn start_dynamic_child(&mut self, substrate: &mut S) -> Result<Option<Pid>, SubErr<S>> {
        let (core_spec, start_fn) = self
            .dynamic_spec
            .as_ref()
            .ok_or(SupervisorHostError::SimpleOneForOneRequiresDynamic)?
            .clone();
        self.core.validate_for_dynamic_start(&core_spec)?;
        let id = core_spec.id.clone();
        let outcome = invoke_starter::<S>(&start_fn, substrate, &id)?;
        match outcome {
            StartOutcome::Started(pid) => {
                self.core
                    .register_dynamic_started_child(substrate, core_spec, pid.clone())?;
                self.drain_pending_starts(substrate)?;
                Ok(Some(pid))
            }
            StartOutcome::Ignored => {
                // OTP simple_one_for_one + {ok, undefined}: reply {ok, undefined}
                // and do not track the child (supervisor.erl:1079-1080).
                self.drain_pending_starts(substrate)?;
                Ok(None)
            }
        }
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
    /// pid result back, then reconcile the starters map against core's
    /// current child set. Called after every core operation that might queue
    /// starts or remove children (`handle_event`, `request_terminate_child`,
    /// `drive_retries`, the post-register path on initial start_child).
    fn drain_pending_starts(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        while let Some(idx) = self.core.next_pending_start() {
            let id = self.core.spec_at(idx).id.clone();
            let starter = self.lookup_starter(&id);
            // The closure has its own error path; we wrap into ChildStartFailed
            // inside invoke_starter so the event the core emits carries the
            // typed source consistently.
            let outcome = match starter {
                Some(s) => invoke_starter::<S>(&s, substrate, &id),
                None => {
                    return Err(SupervisorHostError::MissingStarter { child_id: id });
                }
            };
            self.core.apply_start_outcome(substrate, idx, outcome)?;
        }
        self.reconcile_starters();
        Ok(())
    }

    /// Drop starter entries whose child id no longer appears in core.
    ///
    /// Without this, the `starters` map grows monotonically with the
    /// lifetime count of removed `Temporary` children (each exit leaves a
    /// stale entry). The id is gone from core so the entry is never looked
    /// up again -- not a correctness bug, but a real memory leak in
    /// long-running supervisors with many transient temps. Called after
    /// every `drain_pending_starts` (which itself runs at the end of every
    /// op that may have removed children). O(N) per call; N is the live
    /// child count, typically small. No-op for `SimpleOneForOne` (the
    /// shared `dynamic_spec` is not in this map).
    fn reconcile_starters(&mut self) {
        if self.core.strategy() == RestartStrategy::SimpleOneForOne {
            return;
        }
        // `start_child` registers a child in core and stashes its starter in
        // the same operation, so `starters` covers every live child id and is
        // never smaller than core's child set. The assertion pins that: a
        // future path that registers a child without a starter would trip it
        // in tests rather than silently defeat the guard below.
        debug_assert!(
            self.starters.len() >= self.core.child_count(),
            "starters must cover every live child id"
        );
        // Equal counts therefore mean no stale (removed-child) entry exists,
        // so the common per-event path skips the HashSet allocation and the
        // per-child atom clones entirely.
        if self.starters.len() == self.core.child_count() {
            return;
        }
        let live_ids: std::collections::HashSet<Atom> = (0..self.core.child_count())
            .map(|i| self.core.spec_at(i).id.clone())
            .collect();
        self.starters.retain(|id, _| live_ids.contains(id));
    }

    /// Resolve the starter closure to use for a given child id.
    ///
    /// For `SimpleOneForOne`, every dynamic child shares the single starter
    /// stashed in `dynamic_spec` at construction time; for the other
    /// strategies, the starter is keyed by spec id.
    fn lookup_starter(&self, id: &Atom) -> Option<StartFn<S>> {
        if self.core.strategy() == RestartStrategy::SimpleOneForOne {
            self.dynamic_spec.as_ref().map(|(_, sf)| sf.clone())
        } else {
            self.starters.get(id).cloned()
        }
    }
}

// ---------------------------------------------------------------------------
// Free-function driver helpers (concrete Node).
// ---------------------------------------------------------------------------

/// Feed one [`NodeEvent`] (from [`Node::poll`]) into the supervisor host,
/// routing peer lifecycle into `SubstrateEvent::NodeUp` / `NodeDown`.
///
/// The blocking node delivers peer connect/disconnect as
/// [`NodeEvent::PeerConnected`] / [`NodeEvent::PeerDisconnected`] in the
/// `Vec<NodeEvent>` returned by [`Node::poll`] -- not the mailbox. This maps
/// them onto the substrate-neutral peer lifecycle the supervisor core drives:
///
/// - [`NodeEvent::PeerConnected`] -> [`SubstrateEvent::NodeUp`]
/// - [`NodeEvent::PeerDisconnected`] -> [`SubstrateEvent::NodeDown`] with the
///   typed [`erly_node_blocking::NodeDownCause`] lowered to its OTP `nodedown_reason` atom term.
/// - All other [`NodeEvent`] variants are silently ignored (`Ok(())`).
///
/// Drive this from the poll loop alongside the mailbox drain:
///
/// ```ignore
/// for ev in node.poll(timeout) {
///     handle_node_event(&mut sup, &mut node, ev)?;
/// }
/// while let Ok(Some(ev)) = sup.mailbox().try_recv() {
///     sup.handle_mailbox_event(ev, &mut node)?;
/// }
/// ```
///
/// # Errors
///
/// Returns [`SupervisorHostError::Substrate`] if a substrate `send`,
/// `monitor`, or `demonitor` call fails while processing the event.
pub fn handle_node_event(
    host: &mut SupervisorHost<Node>,
    node: &mut Node,
    event: NodeEvent,
) -> Result<(), SupervisorHostError<NodeError>> {
    let substrate_event = match event {
        NodeEvent::PeerConnected { node: peer, .. } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        _ => return Ok(()),
    };
    host.handle_event(node, substrate_event)
}

/// Invoke a starter closure and wrap any error as `ChildStartFailed`,
/// preserving the typed substrate-error source.
fn invoke_starter<S: NodeSubstrate>(
    start_fn: &StartFn<S>,
    substrate: &mut S,
    id: &Atom,
) -> Result<StartOutcome, SubErr<S>> {
    start_fn(substrate).map_err(|e| SupervisorHostError::ChildStartFailed {
        id: id.clone(),
        source: e,
    })
}

// ---------------------------------------------------------------------------
// Concrete blocking driver (the `run_drive_loop` analogue, ADR 0034).
// ---------------------------------------------------------------------------

impl SupervisorHost<Node> {
    /// Synchronously terminate a child by id.
    ///
    /// On `Ok(())`, the child is dead and its entry has been removed (or
    /// retained per `RestartType`, mirroring OTP). On `Err`, see the
    /// `SupervisorHostError` variants for partial state: in particular,
    /// `SupervisorTerminated` means the supervisor's own mailbox died
    /// mid-shutdown, in which case the in-flight termination is drained but
    /// the child entry may remain in [`which_children`](Self::which_children)
    /// for inspection.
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

    /// On supervisor death: synthesise the awaited DOWN(s) so the in-flight
    /// `PendingTermination` does not leak, then drain buffered re-dispatch
    /// events. The supervisor is dying, so we deliberately drive `self.core`
    /// directly rather than through the bridge's `handle_event` wrapper --
    /// the wrapper would call `drain_pending_starts`, invoking user closures
    /// to spawn fresh children for a dying supervisor. Errors are ignored.
    ///
    /// For a group-restart strategy (`OneForAll` / `RestForOne`), `pump_next`
    /// sets one awaiting child per remaining-to-terminate child, so we loop
    /// `pending_await` -> synthesise -> dispatch until the whole group
    /// sequence completes. Without the loop, a buffered child-DOWN re-fed
    /// via `next_buffered` while a new `pending_termination` is set
    /// re-buffers itself indefinitely.
    fn drain_in_flight_on_death(&mut self, node: &mut Node) {
        while let Some(info) = self.core.pending_await() {
            let down = SubstrateEvent::MonitorDown {
                ref_: info.mon_ref,
                target: erly_node_substrate::MonitorDownTarget::Pid(info.pid),
                reason: killed_term(),
            };
            let _ = self.core.handle_event(node, down);
        }
        while let Some(event) = self.core.next_buffered() {
            let _ = self.core.handle_event(node, event);
        }
        while self.core.next_pending_start().is_some() {}
        // No `reconcile_starters` call here: the supervisor is dying and
        // the struct drops immediately after `SupervisorTerminated` returns,
        // freeing the starters map along with everything else. (The
        // contract differs from `drain_pending_starts`, which always
        // reconciles -- intentional.)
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
                        // BrutalKill, Infinity, and post-escalation children
                        // carry no shutdown deadline: the awaited MonitorDown,
                        // or the supervisor's own death, is the only thing that
                        // can advance the sequence. Park on the mailbox rather
                        // than re-arming a slice that would re-check nothing.
                        // OTP does the same -- `shutdown/1` waits on a bare
                        // `receive {'DOWN', ...}` with no `after` for
                        // `brutal_kill` (`supervisor.erl:1609-1626`) and for
                        // the post-escalation wait that follows
                        // `exit(Pid, kill)` (`supervisor.erl:1642-1655`); only
                        // the timed clause has an `after`, and `infinity`
                        // never fires it.
                        _ => self.mailbox().recv_blocking().map(Some),
                    };
                    match recv_result {
                        Ok(Some(event)) => {
                            self.handle_event(node, SubstrateEvent::from(event))?;
                        }
                        Ok(None) => {
                            // Slice elapsed with no event; re-check the deadline.
                        }
                        Err(MailboxError::Killed { reason }) => {
                            // The supervisor's own subscription was torn down;
                            // drain the in-flight termination cleanly, then
                            // surface SupervisorTerminated so the caller stops.
                            self.drain_in_flight_on_death(node);
                            return Err(SupervisorHostError::SupervisorTerminated { reason });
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
