//! Async drive loop for the substrate-generic supervisor host.
//!
//! Wires [`erly_supervisor_host_core::SupervisorHost`] onto
//! [`erly_node_tokio::Node`] so a Rust-side BEAM node can run an OTP
//! supervisor tree under tokio. The supervisor state machine, restart
//! strategies, and child tracking live in the core crate; this bridge adds:
//!
//! - A user-facing [`ChildSpec`] that pairs the metadata-only core spec with
//!   an async `start_fn` closure (`Arc<dyn Fn(&Node) -> BoxFuture<...>>`).
//! - A [`SupervisorHost`] wrapper that stores the user closures alongside the
//!   core state machine and drains the core's pending-start queue by awaiting
//!   the right closure for each restart.
//! - Async shutdown ergonomics
//!   ([`handle_mailbox_event`](SupervisorHost::handle_mailbox_event),
//!   [`terminate_child`](SupervisorHost::terminate_child),
//!   [`drive_pending`](SupervisorHost::drive_pending)) that own the
//!   `AsyncMailbox::recv` await and the shutdown deadline clock.
//!
//! Bring-your-own-substrate callers link
//! [`erly_supervisor_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a tokio [`Node`], register children with
//! [`SupervisorHost::start_child`], then drain mailbox and peer-lifecycle
//! events from your async loop.
//!
//! ```no_run
//! use std::sync::Arc;
//! use erly_node_tokio::{MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig};
//! use erly_supervisor_host_tokio::{
//!     handle_node_event, ChildSpec, ChildType, Modules, RestartStrategy,
//!     RestartType, Shutdown, StartOutcome, SupervisorHost,
//! };
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig::default())?;
//! let mut sup = SupervisorHost::with_node(
//!     &node, RestartStrategy::OneForOne, 5, 60,
//! ).await?;
//!
//! sup.start_child(&node, ChildSpec {
//!     id: Atom::known("worker"),
//!     start_fn: Arc::new(|node| Box::pin(async move {
//!         let (pid, _mb) = node.spawn_local(MailboxOptions {
//!             policy: MailboxOverflowPolicy::Unbounded,
//!             trap_exit: false,
//!         }).await;
//!         Ok(StartOutcome::Started(pid))
//!     })),
//!     restart_type: RestartType::Permanent,
//!     shutdown: Shutdown::Timeout(5_000),
//!     child_type: ChildType::Worker,
//!     modules: Modules::Dynamic,
//!     significant: false,
//! }).await?;
//!
//! loop {
//!     // Drain peer connect/disconnect events first.
//!     for ev in node.take_pending_events().await {
//!         handle_node_event(&mut sup, &node, ev).await?;
//!     }
//!     // Await one mailbox event; break when the supervisor's mailbox is gone.
//!     match sup.mailbox().recv().await {
//!         Ok(ev) => sup.handle_mailbox_event(ev, &node).await?,
//!         Err(_closed) => break,
//!     }
//!     if sup.has_pending_retries() {
//!         sup.drive_retries(&node).await?;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Arm [`Node::pending_events_notified`] in a `tokio::select!` alongside the
//! mailbox `recv` if you want peer-lifecycle events to wake the loop without
//! waiting for a mailbox event.
//!
//! ## Background
//!
//! An OTP supervisor is a process that starts, monitors, and restarts child
//! processes according to a restart strategy; [`erly_supervisor_host_core`]
//! implements that state machine and explains the concept. This bridge exists
//! because the closure that starts each child has a runtime-shaped signature
//! (asynchronous here, synchronous under the blocking sibling), so it cannot
//! live in the runtime-neutral core. The bridge stores those closures, drains
//! the core's pending-start queue by awaiting the right closure, and for the
//! tokio `Node` pumps shutdown to completion so a caller does not have to.
//!
//! ## Main types
//!
//! - [`SupervisorHost`] - the host handle. Construct via
//!   [`with_node`](SupervisorHost::with_node) for the named strategies, or
//!   [`with_node_dynamic`](SupervisorHost::with_node_dynamic) for
//!   `SimpleOneForOne`.
//! - [`ChildSpec`] - child specification plus async start closure.
//! - [`handle_node_event`] - feeds peer lifecycle from
//!   [`Node::take_pending_events`] into the host.
//! - [`SupervisorHost::terminate_child`],
//!   [`SupervisorHost::handle_mailbox_event`], and
//!   [`SupervisorHost::drive_pending`] run termination to completion
//!   asynchronously.
//!
//! ## Related crates
//!
//! - `erly-supervisor-host-core` - the substrate-generic supervisor state
//!   machine this bridge drives.
//! - `erly-supervisor-host-blocking` - synchronous sibling over
//!   `erly-node-blocking`.
//! - `erly-supervisor` - client-side codec for querying a remote node's
//!   supervisor.
//! - `erly-node-tokio` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Tokio. Depends on `erly-node-tokio` for the concrete substrate and
//! `erly-supervisor-host-core` for the state machine. The crate is
//! `forbid(unsafe_code)`. The public async surface is cancellation-safe:
//! dropping a future leaves the host state consistent. For a synchronous
//! drive loop, use the `-blocking` sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_node_tokio::node_down_reason_term;
use erly_supervisor_host_core::killed_term;
use erly_symbols::Ref;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_substrate::SubstrateEvent;
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeError, NodeEvent};
pub use erly_symbols::{Atom, Pid};

pub use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildStatus, ChildType, Modules, PendingAwait, RestartStrategy,
    RestartType, Shutdown, StartError, StartOutcome, SupervisorEvent, WhichChild,
};

/// Crate error specialised to the tokio node's substrate error.
pub type SupervisorHostError = erly_supervisor_host_core::SupervisorHostError<NodeError>;

/// Boxed async future returned by a [`StartFn`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// User-facing async start closure:
/// `Arc<dyn Fn(&Node) -> BoxFuture<Result<StartOutcome, StartError>>>`.
///
/// The closure receives `&Node` and must either allocate + subscribe a local
/// pid (returning [`StartOutcome::Started`]) or return
/// [`StartOutcome::Ignored`] (OTP's `ignore` return: spec retained for
/// non-temporary children). The supervisor invokes this on every start and
/// restart.
///
/// The "+ subscribe" is load-bearing: the supervisor monitors the pid on
/// registration, and a node with no trace of it answers with an immediate
/// `noproc` DOWN, which reads as a child that died at once. A link or a
/// monitor works too, for an identity the node hosts on behalf of something
/// else. See [`StartOutcome::Started`] for the detail.
pub type StartFn = Arc<
    dyn for<'a> Fn(&'a Node) -> BoxFuture<'a, Result<StartOutcome, StartError>>
        + Send
        + Sync
        + 'static,
>;

/// User-facing child specification: metadata + an async `start_fn` closure.
///
/// Mirrors OTP `supervisor:child_spec()` and the blocking sibling's
/// `ChildSpec<S>`. The metadata fields are forwarded into
/// [`erly_supervisor_host_core::ChildSpec`]; the async closure is held in the
/// bridge's starter map and `.await`ed whenever the core asks for a restart.
pub struct ChildSpec {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// Async function that starts (or re-starts) the child process.
    pub start_fn: StartFn,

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

impl std::fmt::Debug for ChildSpec {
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

impl ChildSpec {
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

/// A local supervisor tree hosted by a tokio [`Node`].
///
/// Wraps [`erly_supervisor_host_core::SupervisorHost<AsyncMailbox>`] with the
/// user-facing async closure-bearing [`ChildSpec`]. The wrapper stores each
/// child's `start_fn` in a starter map keyed by spec id; for
/// [`RestartStrategy::SimpleOneForOne`] the shared dynamic spec's starter is
/// held separately (the OTP shared-spec semantics).
///
/// The supervisor does not own a task; the caller drives it from their own
/// async loop via [`handle_mailbox_event`](Self::handle_mailbox_event) +
/// [`drive_retries`](Self::drive_retries).
pub struct SupervisorHost {
    core: erly_supervisor_host_core::SupervisorHost<AsyncMailbox>,
    /// Starter closures keyed by spec id (every strategy except
    /// `SimpleOneForOne`).
    starters: HashMap<Atom, StartFn>,
    /// The shared dynamic spec + starter under `SimpleOneForOne`. Set
    /// **once** at construction via [`Self::with_node_dynamic`]; each
    /// [`Self::start_dynamic_child`] spawns a new instance using the same
    /// metadata + closure (OTP shared-spec semantics). `None` for
    /// non-`SimpleOneForOne` supervisors.
    dynamic_spec: Option<(erly_supervisor_host_core::ChildSpec, StartFn)>,
}

impl SupervisorHost {
    /// Create a new `SupervisorHost` hosted by `node`. Allocates a local pid
    /// with a trap-exit mailbox via [`Node::substrate`].
    ///
    /// Use this for `OneForOne` / `OneForAll` / `RestForOne` strategies. For
    /// `SimpleOneForOne`, use [`Self::with_node_dynamic`] instead: that
    /// strategy needs a shared spec set at construction.
    ///
    /// Returns [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] if
    /// `strategy` is `SimpleOneForOne`: every dynamic child shares one
    /// child spec, so storing per-call specs would let one child's restart
    /// silently use another's closure.
    pub async fn with_node(
        node: &Node,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SupervisorHostError> {
        if strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        let mut sub = node.substrate().await;
        let core = erly_supervisor_host_core::SupervisorHost::with_substrate(
            &mut sub,
            strategy,
            max_restarts,
            max_seconds,
        )?;
        Ok(Self {
            core,
            starters: HashMap::new(),
            dynamic_spec: None,
        })
    }

    /// Create a new `SimpleOneForOne` `SupervisorHost`, stashing the shared
    /// child spec used for every dynamic child.
    ///
    /// OTP `simple_one_for_one` keeps a single shared child spec set at
    /// supervisor init; each dynamic child instance is spawned from that one
    /// spec. On restart, OTP reuses the same spec for the failed child. This
    /// constructor mirrors that:
    /// `shared_spec` is the one-and-only child template, and every
    /// [`Self::start_dynamic_child`] call spawns a new instance via the
    /// shared `start_fn`. For per-instance differentiation, encode it via
    /// the closure's captured state (e.g. `Arc<AtomicU64>` for a counter).
    pub async fn with_node_dynamic(
        node: &Node,
        max_restarts: u32,
        max_seconds: u64,
        shared_spec: ChildSpec,
    ) -> Result<Self, SupervisorHostError> {
        let mut sub = node.substrate().await;
        let core = erly_supervisor_host_core::SupervisorHost::with_substrate(
            &mut sub,
            RestartStrategy::SimpleOneForOne,
            max_restarts,
            max_seconds,
        )?;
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
    pub fn set_auto_shutdown(&mut self, policy: AutoShutdown) -> Result<(), SupervisorHostError> {
        self.core.set_auto_shutdown(policy)
    }

    /// The supervisor's own local pid.
    pub fn self_pid(&self) -> &Pid {
        self.core.self_pid()
    }

    /// The supervisor's own async mailbox.
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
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
    pub async fn escalate_in_flight(&mut self, node: &Node) -> Result<(), SupervisorHostError> {
        let mut sub = node.substrate().await;
        self.core.escalate_in_flight(&mut sub)
    }

    /// Add a child to the supervisor and start it immediately.
    ///
    /// On a `register_started_child` failure the bridge calls
    /// `node.terminate_local(&pid).await` to tear down the just-spawned pid;
    /// **any side effects the `start_fn` closure performed beyond
    /// `node.spawn_local` are NOT undone** (a `tokio::spawn`ed task the
    /// closure started, an external-service registration, a sender added to
    /// a global channel). Best-effort cleanup. Reachable only for foreign
    /// substrates whose `monitor` can fail; the shipped `erly-node-tokio`
    /// `Node` is infallible here.
    ///
    /// Returns `Ok(Some(pid))` when the child started successfully, or
    /// `Ok(None)` when the start function returned
    /// [`StartOutcome::Ignored`] and the child spec was retained (or dropped
    /// if the child is `Temporary`).
    pub async fn start_child(
        &mut self,
        node: &Node,
        spec: ChildSpec,
    ) -> Result<Option<Pid>, SupervisorHostError> {
        let core_spec = spec.to_core();
        self.core.validate_for_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let outcome = invoke_starter(&start_fn, node, &id).await?;
        match outcome {
            StartOutcome::Started(pid) => {
                // Register with core BEFORE stashing the starter so a
                // failure does not leave a stale starter entry. On
                // `register_started_child` failure (substrate.monitor
                // errored -- foreign-substrate only, the shipped nodes are
                // infallible), terminate the just-spawned pid so it does
                // not linger as a substrate-side orphan; the user never
                // sees it (start_child returns the error, no pid).
                let register_outcome = {
                    let mut sub = node.substrate().await;
                    self.core
                        .register_started_child(&mut sub, core_spec, pid.clone())
                };
                if let Err(e) = register_outcome {
                    node.terminate_local(&pid).await;
                    return Err(e);
                }
                self.starters.insert(id, start_fn);
                self.drain_pending_starts(node).await?;
                Ok(Some(pid))
            }
            StartOutcome::Ignored => {
                // OTP handle_start_child line 1395-1396: `{ok, undefined}`
                // when the child is temporary -> State unchanged (spec not
                // added). For non-temporary the spec is saved with
                // `pid=undefined`.
                {
                    let mut sub = node.substrate().await;
                    self.core.register_ignored_child(&mut sub, core_spec)?;
                }
                self.starters.insert(id, start_fn);
                self.drain_pending_starts(node).await?;
                Ok(None)
            }
        }
    }

    /// Spawn a fresh dynamic child instance under a `SimpleOneForOne`
    /// supervisor.
    ///
    /// Uses the shared spec stashed at [`Self::with_node_dynamic`] time;
    /// per-instance state must be encoded via the closure's captures (an
    /// `Arc<AtomicU64>` counter, an `Arc<Mutex<Args>>`, etc.). On restart,
    /// the same shared closure is re-invoked for the dead child.
    ///
    /// Returns [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] if
    /// this supervisor was constructed via [`Self::with_node`] (not
    /// `with_node_dynamic`), because no shared spec is stored.
    ///
    /// Returns `Ok(Some(pid))` on success, or `Ok(None)` when the start
    /// function returned [`StartOutcome::Ignored`]: in the
    /// `simple_one_for_one` case the child is not tracked (OTP replies
    /// `{ok, undefined}` and discards the entry). Returns an error if the
    /// start function failed or the supervisor was constructed without a
    /// shared spec.
    pub async fn start_dynamic_child(
        &mut self,
        node: &Node,
    ) -> Result<Option<Pid>, SupervisorHostError> {
        let (core_spec, start_fn) = self
            .dynamic_spec
            .as_ref()
            .ok_or(SupervisorHostError::SimpleOneForOneRequiresDynamic)?
            .clone();
        self.core.validate_for_dynamic_start(&core_spec)?;
        let id = core_spec.id.clone();
        let outcome = invoke_starter(&start_fn, node, &id).await?;
        match outcome {
            StartOutcome::Started(pid) => {
                {
                    let mut sub = node.substrate().await;
                    self.core
                        .register_dynamic_started_child(&mut sub, core_spec, pid.clone())?;
                }
                self.drain_pending_starts(node).await?;
                Ok(Some(pid))
            }
            StartOutcome::Ignored => {
                // OTP simple_one_for_one + {ok, undefined}: reply {ok, undefined}
                // and do not track the child (supervisor.erl:1079-1080).
                self.drain_pending_starts(node).await?;
                Ok(None)
            }
        }
    }

    /// Request termination of a child by id. Returns once the exit signal has
    /// been sent (NOT once the child is dead); use the synchronous
    /// [`terminate_child`](Self::terminate_child) for the await-to-dead variant.
    pub async fn request_terminate_child(
        &mut self,
        node: &Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError> {
        {
            let mut sub = node.substrate().await;
            self.core.request_terminate_child(&mut sub, id)?;
        }
        self.drain_pending_starts(node).await
    }

    /// Process one driver-fed [`SubstrateEvent`].
    ///
    /// Lower-level than [`handle_mailbox_event`](Self::handle_mailbox_event):
    /// the caller constructs the [`SubstrateEvent`] (e.g. when driving the
    /// supervisor over a custom event source).
    pub async fn handle_event(
        &mut self,
        node: &Node,
        event: SubstrateEvent,
    ) -> Result<(), SupervisorHostError> {
        {
            let mut sub = node.substrate().await;
            self.core.handle_event(&mut sub, event)?;
        }
        self.drain_pending_starts(node).await
    }

    /// Process a single concrete mailbox event.
    ///
    /// If the event is [`MailboxEvent::Killed`], the supervisor's own mailbox
    /// is gone and it cannot continue. The Killed event is not forwarded to
    /// the core, which would map it to a substrate `Exit` and falsely trigger
    /// restart logic on the now-dead supervisor. Instead this returns
    /// [`SupervisorHostError::SupervisorTerminated`] so the caller's `?`
    /// propagates the death; any in-flight termination is drained first so the
    /// state machine does not leak a dangling `PendingTermination`. The
    /// surviving child pids stay in [`Self::which_children`] for the caller to
    /// terminate before dropping the host.
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), SupervisorHostError> {
        if let MailboxEvent::Killed { reason, .. } = event {
            self.drain_in_flight_on_death(node).await;
            return Err(SupervisorHostError::SupervisorTerminated { reason });
        }
        self.handle_event(node, SubstrateEvent::from(event)).await
    }

    /// On supervisor death: synthesise the awaited DOWN(s) so the in-flight
    /// `PendingTermination` does not leak, then drain buffered re-dispatch
    /// events. The supervisor is dying, so we deliberately drive `core`
    /// directly rather than through the bridge's `handle_event` wrapper --
    /// the wrapper would call `drain_pending_starts`, invoking user closures
    /// to spawn fresh children for a dying supervisor. Errors are ignored.
    ///
    /// For a group-restart strategy (`OneForAll` / `RestForOne`), `pump_next`
    /// sets one awaiting child per remaining-to-terminate child, so we loop
    /// `pending_await` -> synthesise -> dispatch until the whole group
    /// sequence completes. Without the loop, a buffered child-DOWN re-fed via
    /// `next_buffered` while a new `pending_termination` is set re-buffers
    /// itself indefinitely.
    async fn drain_in_flight_on_death(&mut self, node: &Node) {
        while let Some(info) = self.pending_await() {
            let down = SubstrateEvent::MonitorDown {
                ref_: info.mon_ref,
                target: erly_node_substrate::MonitorDownTarget::Pid(info.pid),
                reason: killed_term(),
            };
            let mut sub = node.substrate().await;
            let _ = self.core.handle_event(&mut sub, down);
        }
        // Drain buffered events with the core directly (no closure invocation).
        // These dispatch via `dispatch_idle` (pending_termination is now None);
        // they may queue pending starts which we then drop below.
        while let Some(event) = self.core.next_buffered() {
            let mut sub = node.substrate().await;
            let _ = self.core.handle_event(&mut sub, event);
        }
        // Drop any pending starts the drain queued: the supervisor is dying;
        // there is nobody to run them. Leaving the queue non-empty would
        // resurface on the next operation as a stale request.
        while self.core.next_pending_start().is_some() {}
        // No `reconcile_starters` call here: the supervisor is dying and
        // the struct drops immediately after `SupervisorTerminated` returns,
        // freeing the starters map along with everything else. (The
        // contract differs from `drain_pending_starts`, which always
        // reconciles -- intentional.)
    }

    /// Retry deferred (re-)starts of every `restarting` child.
    pub async fn drive_retries(&mut self, node: &Node) -> Result<(), SupervisorHostError> {
        {
            let mut sub = node.substrate().await;
            self.core.drive_retries(&mut sub)?;
        }
        self.drain_pending_starts(node).await
    }

    /// Synchronously terminate a child by id, awaiting until the child is
    /// dead and its entry removed.
    ///
    /// This drains the supervisor's own mailbox internally until the
    /// termination completes. The caller's outer loop must not race the
    /// mailbox concurrently with this call, or DOWNs may be eaten by the
    /// outer loop.
    pub async fn terminate_child(
        &mut self,
        node: &Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError> {
        self.request_terminate_child(node, id).await?;
        self.drive_pending(node).await
    }

    /// Pump the supervisor's own mailbox until no termination is in flight
    /// and no buffered events remain.
    ///
    /// Mirrors the blocking sibling's `drive_pending`: it owns the
    /// `AsyncMailbox::recv` await + the shutdown deadline clock that the
    /// substrate-neutral state machine deliberately does not.
    pub async fn drive_pending(&mut self, node: &Node) -> Result<(), SupervisorHostError> {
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
                    let recv_outcome: RecvOutcome = match info.shutdown {
                        Shutdown::Timeout(ms) if !info.escalated => {
                            let deadline = Duration::from_millis(ms);
                            let elapsed = started.elapsed();
                            if elapsed >= deadline {
                                self.escalate_in_flight(node).await?;
                                continue;
                            }
                            recv_with_timeout(self.mailbox(), deadline - elapsed).await
                        }
                        // BrutalKill, Infinity, and post-escalation children
                        // have no shutdown deadline: the awaited MonitorDown
                        // (or the supervisor's own death) is the only event
                        // that advances the sequence, so await the mailbox
                        // directly instead of re-arming a periodic timer.
                        _ => recv_next(self.mailbox()).await,
                    };
                    match recv_outcome {
                        RecvOutcome::Event(boxed) => match *boxed {
                            MailboxEvent::Killed { reason, .. } => {
                                // Supervisor's own mailbox is gone; drain the
                                // in-flight termination cleanly, then surface
                                // SupervisorTerminated so the caller stops.
                                self.drain_in_flight_on_death(node).await;
                                return Err(SupervisorHostError::SupervisorTerminated { reason });
                            }
                            other => {
                                self.handle_event(node, SubstrateEvent::from(other)).await?;
                            }
                        },
                        RecvOutcome::Closed => {
                            // Mailbox closed without an explicit kill reason;
                            // treat as the same supervisor-death event with a
                            // synthetic `killed` reason.
                            self.drain_in_flight_on_death(node).await;
                            return Err(SupervisorHostError::SupervisorTerminated {
                                reason: killed_term(),
                            });
                        }
                        RecvOutcome::Timeout => {
                            // Slice elapsed with no event; re-check the deadline.
                        }
                    }
                }
                None => match self.core.next_buffered() {
                    Some(event) => {
                        self.handle_event(node, event).await?;
                    }
                    None => break,
                },
            }
        }
        Ok(())
    }

    /// Drain core's pending-start queue, awaiting each starter and feeding
    /// the pid result back, then reconcile the starters map against core's
    /// current child set. Called after every core operation that might
    /// queue starts or remove children.
    async fn drain_pending_starts(&mut self, node: &Node) -> Result<(), SupervisorHostError> {
        while let Some(idx) = self.core.next_pending_start() {
            let id = self.core.spec_at(idx).id.clone();
            // A missing starter is a bridge invariant violation, not a panic:
            // surface the typed MissingStarter error, matching the blocking
            // sibling (erly-supervisor-host-blocking::drain_pending_starts) and
            // the contract documented on the variant itself.
            let outcome = match self.lookup_starter(&id) {
                Some(starter) => invoke_starter(&starter, node, &id).await,
                None => return Err(SupervisorHostError::MissingStarter { child_id: id }),
            };
            let mut sub = node.substrate().await;
            self.core.apply_start_outcome(&mut sub, idx, outcome)?;
        }
        self.reconcile_starters();
        Ok(())
    }

    /// Drop starter entries whose child id no longer appears in core.
    ///
    /// Without this, the `starters` map grows monotonically with the
    /// lifetime count of removed `Temporary` children (each exit leaves a
    /// stale entry). The id is gone from core so the entry is never looked
    /// up again; it is not a correctness bug, but a real memory leak in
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

    fn lookup_starter(&self, id: &Atom) -> Option<StartFn> {
        if self.core.strategy() == RestartStrategy::SimpleOneForOne {
            self.dynamic_spec.as_ref().map(|(_, sf)| sf.clone())
        } else {
            self.starters.get(id).cloned()
        }
    }
}

/// Outcome of a bounded mailbox `recv`. `Event` is boxed because
/// [`MailboxEvent`] is large; an in-place variant would balloon every variant
/// to the largest size.
enum RecvOutcome {
    Event(Box<MailboxEvent>),
    Closed,
    Timeout,
}

/// `AsyncMailbox::recv` bounded by `dur` (tokio's `timeout`).
async fn recv_with_timeout(mb: &mut AsyncMailbox, dur: Duration) -> RecvOutcome {
    match tokio::time::timeout(dur, mb.recv()).await {
        Ok(Ok(event)) => RecvOutcome::Event(Box::new(event)),
        Ok(Err(_closed)) => RecvOutcome::Closed,
        Err(_elapsed) => RecvOutcome::Timeout,
    }
}

/// `AsyncMailbox::recv` with no deadline. Used when a termination has no
/// shutdown timeout to enforce (BrutalKill, Infinity, or an escalated child):
/// the awaited MonitorDown or the supervisor's own death is the only event
/// that can advance the sequence, so a bounded poll would only re-arm a timer
/// with nothing to re-check on each wake.
///
/// Matches OTP, whose `shutdown/1` waits on a bare `receive {'DOWN', ...}` with
/// no `after` clause for `brutal_kill` (`supervisor.erl:1609-1626`) and for the
/// post-escalation wait that follows `exit(Pid, kill)` (`:1644-1656`); the
/// timed clause's `after Time` is the only bounded wait, and `infinity` never
/// fires it.
async fn recv_next(mb: &mut AsyncMailbox) -> RecvOutcome {
    match mb.recv().await {
        Ok(event) => RecvOutcome::Event(Box::new(event)),
        Err(_closed) => RecvOutcome::Closed,
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Feed one [`NodeEvent`] from the node's event stream into the supervisor.
///
/// Symmetric to `erly-supervisor-host-blocking::handle_node_event`:
///
/// - [`NodeEvent::PeerConnected`] -> `SubstrateEvent::NodeUp(peer)`: routes
///   to the supervisor core, which may trigger group-restart logic on nodeup.
/// - [`NodeEvent::PeerDisconnected`] -> `SubstrateEvent::NodeDown { .. }`:
///   the typed [`erly_node_tokio::NodeDownCause`] is lowered to its OTP `nodedown_reason` atom
///   term. Routes to the supervisor core.
/// - All other variants (SpawnRequest, InboundHandshakeFailed) are silently
///   ignored.
///
/// Use from a drive loop alongside the mailbox drain:
///
/// ```ignore
/// for ev in node.take_pending_events().await {
///     handle_node_event(&mut sup, &node, ev).await?;
/// }
/// ```
///
/// # Errors
///
/// Returns [`SupervisorHostError::Substrate`] if a substrate `send`,
/// `monitor`, or `demonitor` call fails while processing the event.
pub async fn handle_node_event(
    host: &mut SupervisorHost,
    node: &Node,
    event: NodeEvent,
) -> Result<(), SupervisorHostError> {
    let substrate_event = match event {
        NodeEvent::PeerConnected { node: peer, .. } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        _ => return Ok(()),
    };
    host.handle_event(node, substrate_event).await
}

/// Invoke a starter closure and wrap any error as `ChildStartFailed`.
async fn invoke_starter(
    start_fn: &StartFn,
    node: &Node,
    id: &Atom,
) -> Result<StartOutcome, SupervisorHostError> {
    start_fn(node).await.map_err(|e| {
        erly_supervisor_host_core::SupervisorHostError::ChildStartFailed {
            id: id.clone(),
            source: e,
        }
    })
}
