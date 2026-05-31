//! Tokio-runtime bridge for `erly-supervisor-host-core`.
//!
//! `erly-supervisor-host-tokio` is a thin convenience layer that wires
//! [`erly_supervisor_host_core::SupervisorHost`] onto `erly-node-tokio`'s
//! [`Node`]. It re-exports the core types you need to
//! operate the host and adds:
//!
//! - A user-facing [`ChildSpec`] that bundles the metadata-only core spec
//!   with an async `start_fn` closure (`Arc<dyn Fn(&Node) -> BoxFuture<...>>`).
//! - A [`SupervisorHost`] wrapper that stores the user closures alongside the
//!   core state machine and drains the core's pending-start queue by awaiting
//!   the right closure for each restart.
//! - The concrete async drive helpers
//!   ([`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) /
//!   [`terminate_child`](SupervisorHost::terminate_child) /
//!   [`drive_pending`](SupervisorHost::drive_pending)) that own the
//!   `AsyncMailbox::recv` await + the shutdown deadline clock.
//!
//! ## Killed-vs-Exit intercept (by-design.md)
//!
//! [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) intercepts
//! [`MailboxEvent::Killed`] **before** the `From<MailboxEvent>` conversion
//! (which maps `Killed -> Exit` and would tell the supervisor "a linked
//! process died" when in fact its own mailbox is gone). On `Killed` the
//! supervisor surrenders and returns; the consumer tears down.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use erly_supervisor_host_tokio::{SupervisorHost, RestartStrategy, ChildSpec, ChildType, Shutdown, RestartType, Modules};
//! use std::sync::Arc;
//!
//! let node = Node::new(config)?;
//! let mut sup = SupervisorHost::with_node(
//!     &node, RestartStrategy::OneForOne, 5, 5,
//! ).await?;
//!
//! sup.start_child(&node, ChildSpec {
//!     id: atom("worker"),
//!     start_fn: Arc::new(|node| Box::pin(async move {
//!         let (pid, _mb) = node.spawn_local(opts).await;
//!         Ok(pid)
//!     })),
//!     restart_type: RestartType::Permanent,
//!     shutdown: Shutdown::Timeout(5_000),
//!     child_type: ChildType::Worker,
//!     modules: Modules::Dynamic,
//!     significant: false,
//! }).await?;
//!
//! loop {
//!     match sup.mailbox().recv().await {
//!         Ok(ev) => sup.handle_mailbox_event(ev, &node).await?,
//!         Err(_closed) => break,
//!     }
//!     if sup.has_pending_retries() {
//!         sup.drive_retries(&node).await?;
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-supervisor-host-core` (8) and
//! `erly-node-tokio` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeError,
};
use erly_supervisor_host_core::killed_term;
use erly_symbols::{Atom, Pid, Ref};

pub use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildStatus, ChildType, Modules, PendingAwait, RestartStrategy,
    RestartType, Shutdown, SupervisorEvent, WhichChild,
};

/// Crate error specialised to the tokio node's substrate error.
pub type SupervisorHostError = erly_supervisor_host_core::SupervisorHostError<NodeError>;

/// Boxed async future returned by a [`StartFn`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// User-facing async start closure: `Arc<dyn Fn(&Node) -> BoxFuture<Result<Pid, _>>>`.
///
/// The closure receives `&Node` and must allocate + subscribe a local pid
/// (typically via `Node::spawn_local_named` or `Node::spawn_local`) and return
/// it. The supervisor invokes this on every start and restart.
pub type StartFn = Arc<
    dyn for<'a> Fn(&'a Node) -> BoxFuture<'a, Result<Pid, SupervisorHostError>>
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
/// The supervisor does not own a task; the consumer drives it from their own
/// async loop via [`handle_mailbox_event`](Self::handle_mailbox_event) +
/// [`drive_retries`](Self::drive_retries).
pub struct SupervisorHost {
    core: erly_supervisor_host_core::SupervisorHost<AsyncMailbox>,
    starters: HashMap<Atom, StartFn>,
    dynamic_starter: Option<StartFn>,
}

/// How long [`SupervisorHost::drive_pending`] waits per `recv` slice while
/// awaiting a DOWN with no bounded deadline (brutal_kill / infinity, or after
/// escalation).
const DRIVE_SLICE: Duration = Duration::from_millis(50);

impl SupervisorHost {
    /// Create a new `SupervisorHost` hosted by `node`. Allocates a local pid
    /// with a trap-exit mailbox via [`Node::substrate`](erly_node_tokio::Node::substrate).
    pub async fn with_node(
        node: &Node,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SupervisorHostError> {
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
            dynamic_starter: None,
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
    pub async fn start_child(
        &mut self,
        node: &Node,
        spec: ChildSpec,
    ) -> Result<Pid, SupervisorHostError> {
        let core_spec = spec.to_core();
        self.core.validate_for_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let pid = invoke_starter(&start_fn, node, &id).await?;
        self.starters.insert(id, start_fn);
        {
            let mut sub = node.substrate().await;
            self.core
                .register_started_child(&mut sub, core_spec, pid.clone())?;
        }
        self.drain_pending_starts(node).await?;
        Ok(pid)
    }

    /// Add a dynamic child to a `SimpleOneForOne` supervisor.
    pub async fn start_dynamic_child(
        &mut self,
        node: &Node,
        spec: ChildSpec,
    ) -> Result<Pid, SupervisorHostError> {
        let core_spec = spec.to_core();
        self.core.validate_for_dynamic_start(&core_spec)?;
        let id = core_spec.id.clone();
        let start_fn = spec.start_fn;
        let pid = invoke_starter(&start_fn, node, &id).await?;
        self.dynamic_starter = Some(start_fn);
        {
            let mut sub = node.substrate().await;
            self.core
                .register_dynamic_started_child(&mut sub, core_spec, pid.clone())?;
        }
        self.drain_pending_starts(node).await?;
        Ok(pid)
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
    /// the consumer constructs the [`SubstrateEvent`] (e.g. when driving the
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
    /// **Killed intercept (by-design.md):** if the event is
    /// [`MailboxEvent::Killed`], the supervisor's own mailbox is gone --
    /// the supervisor cannot continue. The Killed event is **not** forwarded
    /// to the core (which would map it to a substrate `Exit` and falsely
    /// trigger restart logic on the now-dead supervisor); the consumer is
    /// expected to observe the error and tear the supervisor down. We return
    /// `Ok(())` and leave the core in a state where subsequent calls will
    /// fail gracefully (the mailbox is dead, so `recv` will return Killed
    /// again).
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), SupervisorHostError> {
        if matches!(event, MailboxEvent::Killed { .. }) {
            // Killed-vs-Exit intercept: the supervisor's own mailbox is dead;
            // the From<MailboxEvent> conversion would misroute this to Exit
            // (per by-design.md "Killed-vs-Exit on the substrate seam"). Drop
            // the event; the consumer observes via the next mailbox.recv().
            return Ok(());
        }
        self.handle_event(node, SubstrateEvent::from(event)).await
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
    /// termination completes -- the user's outer loop must NOT race the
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
                        _ => recv_with_timeout(self.mailbox(), DRIVE_SLICE).await,
                    };
                    match recv_outcome {
                        RecvOutcome::Event(boxed) => match *boxed {
                            MailboxEvent::Killed { .. } => {
                                // Supervisor's own mailbox is gone; synthesise
                                // the awaited DOWN as `killed` so the sequence
                                // completes.
                                let down = SubstrateEvent::MonitorDown {
                                    ref_: info.mon_ref.clone(),
                                    target: Term::Pid(info.pid.clone()),
                                    reason: killed_term(),
                                };
                                self.handle_event(node, down).await?;
                            }
                            other => {
                                self.handle_event(node, SubstrateEvent::from(other)).await?;
                            }
                        },
                        RecvOutcome::Closed => {
                            // Same fallback as Killed: synthesise the awaited
                            // DOWN as `killed` so we don't spin.
                            let down = SubstrateEvent::MonitorDown {
                                ref_: info.mon_ref.clone(),
                                target: Term::Pid(info.pid.clone()),
                                reason: killed_term(),
                            };
                            self.handle_event(node, down).await?;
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
    /// the pid result back. Called after every core operation that might
    /// queue starts.
    async fn drain_pending_starts(&mut self, node: &Node) -> Result<(), SupervisorHostError> {
        while let Some(idx) = self.core.next_pending_start() {
            let id = self.core.spec_at(idx).id.clone();
            let starter = self
                .lookup_starter(&id)
                .unwrap_or_else(|| panic!("no starter for restart of child '{id}'"));
            let result = invoke_starter(&starter, node, &id).await;
            let mut sub = node.substrate().await;
            self.core.apply_start_result(&mut sub, idx, result)?;
        }
        Ok(())
    }

    fn lookup_starter(&self, id: &Atom) -> Option<StartFn> {
        if self.core.strategy() == RestartStrategy::SimpleOneForOne {
            self.dynamic_starter.clone()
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

/// Invoke a starter closure and wrap any error as `ChildStartFailed`.
async fn invoke_starter(
    start_fn: &StartFn,
    node: &Node,
    id: &Atom,
) -> Result<Pid, SupervisorHostError> {
    start_fn(node).await.map_err(|e| {
        erly_supervisor_host_core::SupervisorHostError::ChildStartFailed {
            id: id.clone(),
            source: Box::new(e),
        }
    })
}

// Silence unused-import warning for items only used in the public StartFn
// closure body of test-side examples.
#[allow(dead_code)]
const _: MailboxOptions = MailboxOptions {
    policy: MailboxOverflowPolicy::Unbounded,
    trap_exit: false,
};
