//! The `HostOp` wire enum: the typed effect a tokio host task queues for the
//! scheduler to apply under its `&mut ProcessTable`.
//!
//! ADR 0015's decisive constraint (ADR 0014): `ProcessTable` is owned by the
//! `Scheduler` by value, one per scheduler thread, lock-free, never shared. A
//! tokio host task therefore cannot hold `&mut ProcessTable`; every
//! state-mutating `NodeSubstrate` op becomes a `HostOp` pushed through a
//! [`HostOpSender`]. Its underlying `std::sync::mpsc` channel carries the
//! effect; its coalescing notify wakes an idle scheduler. The scheduler holds
//! the receiver and drains it at the slot boundary (C2), applying each op
//! against the `ProcessTable` it owns.
//!
//! This enum is the *wire* between the two halves. It is deliberately built
//! from canonical `erly_symbols` identity types (`Pid`, `Ref`, `Atom`) and
//! already-converted `dreamvm_term::Term` payloads, so the C2 drain consumes
//! it with no further conversion: each variant maps one-to-one onto an
//! existing `ProcessTable` primitive (see the per-variant docs).

use dreamvm_messaging::ProcessEffectError;
use dreamvm_term::OffHeapTerm;
use erly_symbols::{Atom, Pid, Ref};

/// A trusted host-effect sender that wakes the scheduler after queueing work.
///
/// The underlying channel remains the unbounded `std::sync::mpsc` lane used by
/// compiled-in hosts. The optional notify is the scheduler's idle wake: a host
/// callback may finish after the scheduler has parked, so queueing without a
/// wake would leave the effect waiting for the park timeout.
#[derive(Clone)]
pub struct HostOpSender {
    tx: std::sync::mpsc::Sender<HostOp>,
    notify: Option<std::sync::Arc<tokio::sync::Notify>>,
}

/// The scheduler dropped its trusted host-effect receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostOpSendError;

impl std::fmt::Display for HostOpSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scheduler HostOp channel closed")
    }
}

impl std::error::Error for HostOpSendError {}

impl HostOpSender {
    /// Pair the trusted host-effect channel with its scheduler wake signal.
    pub fn new(
        tx: std::sync::mpsc::Sender<HostOp>,
        notify: std::sync::Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            tx,
            notify: Some(notify),
        }
    }

    /// Wrap a channel for a synchronous driver that never parks.
    ///
    /// Background schedulers must use [`Self::new`] so work queued after an
    /// idle transition cannot wait for a polling backstop.
    pub fn without_wake(tx: std::sync::mpsc::Sender<HostOp>) -> Self {
        Self { tx, notify: None }
    }

    /// Queue one effect and wake the scheduler when the queue accepted it.
    pub fn send(&self, op: HostOp) -> Result<(), HostOpSendError> {
        self.tx.send(op).map_err(|_| HostOpSendError)?;
        if let Some(notify) = &self.notify {
            notify.notify_one();
        }
        Ok(())
    }
}

/// Scheduler acknowledgement for an ordered external-ingress fence.
///
/// Equality is identity equality: cloned handles name the same one-shot fence.
pub struct QuiescenceAck(std::sync::Arc<(std::sync::Mutex<QuiescenceState>, std::sync::Condvar)>);

struct QuiescenceState {
    acknowledged: bool,
    handles: usize,
}

impl QuiescenceAck {
    /// Create an unacknowledged fence handle.
    pub fn new() -> Self {
        Self(std::sync::Arc::new((
            std::sync::Mutex::new(QuiescenceState {
                acknowledged: false,
                handles: 1,
            }),
            std::sync::Condvar::new(),
        )))
    }

    /// Wait until the scheduler has drained every ingress operation ordered
    /// before this fence marker.
    pub fn wait(&self) -> bool {
        let (state, wake) = &*self.0;
        let mut state = state.lock().expect("quiescence fence mutex poisoned");
        while !state.acknowledged && state.handles > 1 {
            state = wake.wait(state).expect("quiescence fence mutex poisoned");
        }
        state.acknowledged
    }

    /// Mark the fence observed after the scheduler's ingress pass completes.
    pub fn acknowledge(&self) {
        let (state, wake) = &*self.0;
        state
            .lock()
            .expect("quiescence fence mutex poisoned")
            .acknowledged = true;
        wake.notify_all();
    }
}

impl Clone for QuiescenceAck {
    fn clone(&self) -> Self {
        self.0
            .0
            .lock()
            .expect("quiescence fence mutex poisoned")
            .handles += 1;
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl Drop for QuiescenceAck {
    fn drop(&mut self) {
        let (state, wake) = &*self.0;
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.handles -= 1;
        wake.notify_all();
    }
}

impl Default for QuiescenceAck {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for QuiescenceAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("QuiescenceAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for QuiescenceAck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for QuiescenceAck {}

/// Result of applying a process-owned effect on the scheduler thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEffectOutcome {
    /// A link or monitor was applied.
    Done,
    /// A demonitor completed; `true` means the monitor was active.
    Demonitored(bool),
    /// A timer read or cancel completed with its remaining milliseconds.
    TimerAccess(Option<u64>),
}

type ProcessEffectResult = Result<ProcessEffectOutcome, ProcessEffectError>;
type ProcessEffectSender = tokio::sync::oneshot::Sender<ProcessEffectResult>;

/// One-shot acknowledgement for a scheduler-owned process effect.
///
/// Equality is identity equality so [`HostOp`] remains cloneable and
/// comparable without pretending the one-shot sender is a value.
pub struct ProcessEffectAck(std::sync::Arc<std::sync::Mutex<Option<ProcessEffectSender>>>);

impl ProcessEffectAck {
    /// Create the scheduler-side acknowledgement and caller-side receiver.
    pub fn channel() -> (Self, tokio::sync::oneshot::Receiver<ProcessEffectResult>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self(std::sync::Arc::new(std::sync::Mutex::new(Some(tx)))),
            rx,
        )
    }

    /// Complete the process effect. Repeated completion is a no-op.
    pub fn complete(&self, outcome: ProcessEffectResult) {
        if let Some(tx) = self
            .0
            .lock()
            .expect("process-effect acknowledgement mutex poisoned")
            .take()
        {
            let _ = tx.send(outcome);
        }
    }
}

impl Clone for ProcessEffectAck {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl std::fmt::Debug for ProcessEffectAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ProcessEffectAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for ProcessEffectAck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProcessEffectAck {}

/// The target of a [`HostOp::Send`].
///
/// Mirrors the routing distinction `erly_node_substrate::SendTarget` makes
/// (local pid / local name / remote), but pre-resolved to the C2-drainable
/// shape: a local pid goes to its mailbox via `ProcessTable::send`, a local
/// name resolves via `whereis_name` first, and a remote target routes onto the
/// existing `pending_dist_sends` queue. The remote forms carry the canonical
/// `Pid` / `(node, name)` so the drain reuses the dist send path unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendDest {
    /// A local pid -- `ProcessTable::send(&pid, msg)`.
    LocalPid(Pid),
    /// A local registered name -- `whereis_name(name)` then `send`.
    LocalName(Atom),
    /// A remote pid -- routes onto the dist send queue.
    RemotePid(Pid),
    /// A remote registered name -- `{name, node}` over the dist send queue.
    RemoteName {
        /// The remote node name (as the canonical node atom).
        node: Atom,
        /// The registered name on that node.
        name: Atom,
    },
    /// A peer process alias (OTP 24+) -- routes onto the dist alias-send path.
    AliasRef {
        /// The peer node that owns the alias.
        peer_node: Atom,
        /// The alias reference.
        alias_ref: Ref,
    },
    /// A LOCAL process/channel alias (v0.8 C3) -- routes through the local alias
    /// registry via `ProcessTable::deliver_send_prio`, exactly as a BEAM
    /// `Alias ! Msg` does. The alias resolution decides: a live pid alias
    /// enqueues into its owner's mailbox; a channel alias (the off-VM `call` /
    /// `eval` reply route) hands the term to the waiting channel and unregisters;
    /// an unregistered alias drops silently (BEAM reply-to-a-spent-alias
    /// hygiene).
    ///
    /// `reply_gen_call` routes an `[alias | Ref]`-tagged reply here whenever the
    /// alias ref is local -- OTP `gen:reply` does `Alias ! {Tag, Reply}`
    /// REGARDLESS of local/remote, so a local alias reply must NOT shortcut to
    /// the caller pid's mailbox (that bypasses the alias's deactivate-on-timeout
    /// hygiene and lands a late reply as mailbox garbage where OTP drops it).
    LocalAliasRef {
        /// The local alias reference to route through the alias registry.
        alias_ref: Ref,
    },
}

/// A typed effect a tokio host task queues for the scheduler's slot-boundary
/// drain (ADR 0015 C2).
///
/// Every state-*mutating* `NodeSubstrate` op produces exactly one of these.
/// Pure-alloc / read ops (`local_pid`, `local_ref`, `whereis`,
/// `is_process_alive`, `is_local_pid`) never reach this channel -- they are
/// answered from the Tx's own `Send + Sync` snapshots. The variants are
/// ordered to match the trait's op list so the C2 drain's `match` reads as a
/// direct mapping onto `ProcessTable` primitives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostOp {
    /// The crux: deliver a `'$gen_call'` reply into the caller's mailbox.
    ///
    /// `msg` is the fully-built, already-DREAM-converted `{Mref, Reply}` wire
    /// term. Alias tags route through [`HostOp::Send`] so the alias registry or
    /// distribution path can apply its normal delivery rules.
    /// The drain does `ProcessTable::send(&to, msg)` + a `pending_wakeups`
    /// entry so the parked `receive {Tag, Reply}` re-runs. `send` returning
    /// `false` for an already-exited caller is the benign no-op BEAM's "reply
    /// to a dead caller is dropped" prescribes.
    Reply {
        /// The replying host process. This is the sender in ordinary
        /// `erlang:trace/3` send events.
        from: Pid,
        /// The caller pid (`envelope.from_pid`) to enqueue into.
        to: Pid,
        /// The pre-built `{Tag, Reply}` reply term.
        msg: OffHeapTerm,
    },

    /// Fire-and-forget `send` (OTP `!`).
    ///
    /// The drain routes by [`SendDest`]: local -> `send` / `deliver_send`,
    /// remote -> the `pending_dist_sends` queue.
    ///
    /// `from` is the host's own pid (ADR 0015 Decision 2a). The
    /// `NodeSubstrate::send(target, message)` trait is correctly *senderless* --
    /// a host that needs the receiver to reply embeds the reply target in the
    /// payload (the io host's `{io_reply, MRef, Reply}` goes back to the pid the
    /// inbound `{io_request, From, MRef, _}` named, not to a wire `From`). But
    /// the dist `From` field of a *remote* `!` frame is load-bearing on the
    /// wire, and DREAM mints the `HostOp` next to the host, where its own pid is
    /// known. So the Tx fills `from` with the host's self-pid; the drain uses it
    /// as the dist `From` for the remote arms (replacing the node-local sentinel
    /// the C2 drain used before this widening). Local mailbox delivery ignores
    /// `from` -- a `!`'d message carries no sender in the recipient's mailbox.
    Send {
        /// The host's own pid -- the dist `From` for the remote send arms.
        from: Pid,
        /// Where the message goes.
        dest: SendDest,
        /// The already-DREAM-converted message term.
        msg: OffHeapTerm,
    },

    /// Register `pid` under `name` (`ProcessTable::register_name`).
    ///
    /// This is how `spawn_local_named` lands `file_server_2` in DREAM's own
    /// table (closing the disjoint-name-table gap, ADR 0015 §2). The spawn
    /// itself (slot allocation) is a separate concern handled at the
    /// supervisor / drive-task tier; `HostOp::Register` carries only the
    /// name binding.
    Register {
        /// The name to bind.
        name: Atom,
        /// The pid to bind it to.
        pid: Pid,
    },

    /// Unregister `name` (`ProcessTable::unregister_name`).
    Unregister {
        /// The name to release.
        name: Atom,
    },

    /// Terminate a locally-spawned process and reclaim its slot
    /// (`ProcessTable::exit_process`): unregister its name, fire EXIT to links +
    /// DOWN to monitors, free the slot. Idempotent on an unknown pid. Distinct
    /// from [`HostOp::Exit`], which only *delivers* a signal.
    ///
    /// `reason` selects the exit semantics the drain applies:
    ///
    /// - `None` -> a clean `ExitReason::Normal` teardown. This is the
    ///   trait-driven `terminate_local` path (orderly host shutdown reclaiming
    ///   the slot); a non-trapping linked peer is undisturbed, exactly as
    ///   before this field existed.
    /// - `Some(term)` -> an ABNORMAL exit carrying `term` as the reason (mapped
    ///   through `ExitReason::from_exit_term`, so any non-sentinel term is an
    ///   `Abnormal`). The drain's `exit_process` then propagates `{'EXIT', ..,
    ///   term}` to links and `{'DOWN', .., term}` to monitors. This is the P2
    ///   exit-to-peers path: a supervised host's watcher translates a host-task
    ///   panic into a real `{rust_panic, Msg}` BEAM exit signal so the host's
    ///   peers see a reason, not a silently-closed channel.
    TerminateLocal {
        /// The local pid to terminate.
        pid: Pid,
        /// The exit reason: `None` for a `Normal` teardown, `Some(term)` for an
        /// abnormal exit carrying `term`.
        reason: Option<OffHeapTerm>,
    },

    /// Establish a monitor from `from` to `target`, recorded under `ref_`.
    ///
    /// The Tx mints `ref_` via `local_ref` (so the host knows the monitor ref
    /// synchronously) and queues the table-side bookkeeping here. A remote
    /// target routes onto the dist monitor path in the drain.
    Monitor {
        /// The monitoring process.
        from: Pid,
        /// The monitored target (pid or local name).
        target: MonitorTarget,
        /// The monitor ref the Tx already returned to the host.
        ref_: Ref,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Remove a monitor (`from`'s monitor identified by `ref_`).
    Demonitor {
        /// The process that holds the monitor.
        from: Pid,
        /// The monitor ref to drop.
        ref_: Ref,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Establish a link from `from` to `to`.
    Link {
        /// One end of the link.
        from: Pid,
        /// The other end (local or remote pid).
        to: Pid,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Remove a link from `from` to `to`.
    Unlink {
        /// One end of the link.
        from: Pid,
        /// The other end (local or remote pid).
        to: Pid,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Deliver an exit signal to `to` with `reason` (the `Signal::Exit` path).
    ///
    /// Distinct from [`HostOp::TerminateLocal`]: this *sends* a signal (which a
    /// trap_exit process may catch); it does not unconditionally reclaim a
    /// slot.
    Exit {
        /// The process sending the exit signal.
        from: Pid,
        /// The pid to signal.
        to: Pid,
        /// The exit reason term (already DREAM-converted).
        reason: OffHeapTerm,
    },

    /// Reply to an inbound `SPAWN_REQUEST` (erpc), routed onto the existing
    /// `pending_dist_spawn_req_replies` queue in the drain. Inert for
    /// `file_server_2`; load-bearing for the erpc host.
    SpawnReply {
        /// The request ref the reply correlates to.
        request_ref: Ref,
        /// The pid that issued the `spawn_request` -- OTP's
        /// `{DOP_SPAWN_REPLY, Ref, To, Flags, From}` `To`. The reply must route
        /// back to this pid's node, and it names the requester whose
        /// `receive {spawn_reply, Ref, ...}` is parked. It is not recoverable
        /// from `request_ref` alone, so the host threads it through
        /// `NodeSubstrate::reply_spawn_request(request_ref, requester, response)`
        /// (ADR 0015 Decision 2b, erly ADR 0035).
        requester: Pid,
        /// The accept/refuse response.
        response: SpawnReplyResponse,
    },

    /// Evaluate `catch module:function(args)` on the VM and re-deliver the
    /// outcome to `device_pid` as `{'$file_io_apply_result', token, Result}`
    /// (the native file device's `get_until` VM-apply trampoline, KA-3).
    ///
    /// The native `file_io_server` device drives `io_lib:get_until` over each
    /// read chunk, applying a user-supplied tokenizer (`erl_scan:tokens`) until
    /// it returns `{stop, Result, Buf}`. That apply is loaded bytecode -- it
    /// cannot be special-cased in Rust -- so the sans-io device yields it here
    /// (erly `NodeSubstrate::request_apply`) and the VM evaluates it.
    ///
    /// The drain spawns a transient BEAM process that enters `function(args)`
    /// against `module`, registers a one-shot apply-result route keyed on the
    /// transient pid, and lets it run. `io_lib:get_until` / `erl_scan:tokens`
    /// are pure (no sends/receives), so the transient runs to completion in one
    /// slice and never blocks. When it exits, `run_one` routes its captured
    /// outcome -- the return value, or `{'EXIT', Reason}` if it raised (mirroring
    /// OTP `catch`) -- into `device_pid`'s mailbox as the apply-result message;
    /// the `FileDeviceDriver` picks it up next slot and resumes the loop. One
    /// apply is outstanding per device (the `get_until` caller blocks).
    ApplyMfa {
        /// The device pid awaiting the apply-result.
        device_pid: Pid,
        /// The `get_until` token correlating the result to the suspended request.
        token: u64,
        /// The tokenizer module (e.g. `io_lib`).
        module: Atom,
        /// The tokenizer function (e.g. `get_until`).
        function: Atom,
        /// The apply args (`[S, Data1, Enc, Xtra]`), already DREAM-converted.
        args: Vec<OffHeapTerm>,
    },

    /// Evaluate `catch module:function(args)` on the VM and hand the outcome
    /// back to a NATIVE caller (a rustls TLS hook, the dist coordinator, a
    /// socket op) via a one-shot channel keyed on `token`, rather than into a
    /// device pid's mailbox (contrast [`HostOp::ApplyMfa`], the KA-3
    /// file-device path).
    ///
    /// This is the native-callback-into-BEAM primitive. A Rust native operation
    /// mid-flight needs the result of applying an Erlang fun/MFA (e.g. a custom
    /// `epmd_module:register_node/3`, a TLS `sni_fun`, a socket `select`
    /// resolver). That apply is arbitrary loaded bytecode -- it cannot be
    /// special-cased in Rust -- so the native site yields it here. The caller
    /// deposits a `oneshot::Sender` under `token` in the scheduler's
    /// native-apply registry BEFORE pushing this op; the drain spawns the same
    /// transient applier `HostOp::ApplyMfa` uses, records a native result route,
    /// and on the applier's exit sends the ETF-encoded outcome (the return
    /// value, or `{'EXIT', Reason}` on a raise -- OTP `catch` semantics) down
    /// the channel. The native caller `await`s the receiver OFF the scheduler
    /// thread, so no scheduler thread ever blocks (ADR 0012 amendment,
    /// `docs/stewardship/resilience.md`).
    ///
    /// The one-shot sender is NOT carried in the wire enum: `HostOp` is
    /// `Clone + Eq` and a one-shot sender is neither, so `token` is the
    /// indirection to the deposited sender.
    ApplyMfaNative {
        /// Correlates to the `oneshot::Sender` the caller deposited in the
        /// scheduler's native-apply registry.
        token: u64,
        /// The module to apply.
        module: Atom,
        /// The function to apply.
        function: Atom,
        /// The apply args, already DREAM-converted.
        args: Vec<OffHeapTerm>,
    },

    /// Apply an Erlang CLOSURE (a fun VALUE, not an `M:F`) on the VM and hand the
    /// outcome back to a NATIVE caller via a one-shot channel keyed on `token`.
    ///
    /// The fun sibling of [`HostOp::ApplyMfaNative`]. The convergent consumers
    /// whose callback is a `fun`, not an MFA -- a TLS `sni_fun((ServerName)) ->
    /// SslOpts`, a `verify_fun` per-certificate hook -- cannot express their
    /// target as a module/function pair. They carry the closure itself.
    ///
    /// `fun` is a DREAM closure term (the handle decodes it from the ETF the
    /// native currency speaks; a live closure encoded via `dream_to_etf` on the
    /// consumer side round-trips to a wire-decoded `NEW_FUN_EXT` closure here).
    /// The drain resolves that wire-decoded closure to its loaded lambda
    /// (`resolve_wire_decoded_local_fun`, the same fixup the interpreter's own
    /// `apply/2` / `apply_fun` paths use), then spawns the SAME transient applier
    /// [`HostOp::ApplyMfaNative`] uses -- only the entry differs: it enters the
    /// closure body (`fun_label`, args then captured env in the registers) rather
    /// than an exported `M:F`. On the applier's exit the ETF-encoded outcome (the
    /// return value, or `{'EXIT', Reason}` on a raise -- OTP `catch`) is sent down
    /// the channel; `{'EXIT', undef}` when the closure cannot be resolved to
    /// loaded code (defining module absent, or a stale/alien fun).
    ///
    /// As with [`HostOp::ApplyMfaNative`], the one-shot sender is handed off
    /// out-of-band under `token` (a sender is neither `Clone` nor `Eq`).
    ApplyFunNative {
        /// Correlates to the `oneshot::Sender` the caller deposited in the
        /// scheduler's native-apply registry.
        token: u64,
        /// The closure to apply (a DREAM fun term).
        fun: OffHeapTerm,
        /// The args to apply the closure to, already DREAM-converted.
        args: Vec<OffHeapTerm>,
    },

    /// Arm a native one-shot timer in the draining scheduler's wheel, keyed by
    /// `ref_`, delivering `msg` to `dest` after `after_ms` ms
    /// (`ProcessTable::arm_native_timer_with_ref`, v0.8 C1).
    ///
    /// The drain-side of the push-only substrate timer op: a tokio host task's
    /// [`NodeSubstrate::start_timer`](erly_node_substrate::NodeSubstrate::start_timer)
    /// mints `ref_` (the creation-0 `local_ref` shape) so it can return it
    /// synchronously to the erly gen_server receive-timeout, and queues the
    /// actual wheel arm here. `wrapped` selects the fire shape: `{timeout, Ref,
    /// Msg}` (`true`, `start_timer`) or the bare `Msg` (`false`, `send_after`).
    /// A fired timer is an ordinary message (no new drain path). `owner == dest`
    /// for every current caller (the gen_server arms to self), so no owner is
    /// threaded through the op (v0.8 A6 wiring note).
    ArmNativeTimer {
        /// The host-minted timer ref the wheel is keyed by (the ref the host
        /// already returned to its caller, so [`Self::CancelNativeTimer`] by the
        /// same ref matches).
        ref_: Ref,
        /// The local pid or registered name that receives the fired message.
        dest: OffHeapTerm,
        /// Milliseconds until the timer fires.
        after_ms: u64,
        /// The already-DREAM-converted message term.
        msg: OffHeapTerm,
        /// `true` -> `{timeout, Ref, Msg}`; `false` -> bare `Msg`.
        wrapped: bool,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Cancel the native timer keyed by `ref_` in the draining scheduler's wheel
    /// (`ProcessTable::access_native_timer(ref_, cancel = true)`, v0.8 C1).
    ///
    /// The drain-side of the push-only substrate
    /// [`NodeSubstrate::cancel_timer`](erly_node_substrate::NodeSubstrate::cancel_timer):
    /// the host cannot read the remaining-ms synchronously (it never touches the
    /// wheel), so its `cancel_timer` returns `None` and queues the real cancel
    /// here. The sole consumer (the gen_server `TimeoutTimer`) discards the
    /// remaining-ms and relies on the stale-fire-by-ref drop, so the async cancel
    /// is faithful.
    CancelNativeTimer {
        /// The timer ref to cancel (the one [`Self::ArmNativeTimer`] armed).
        ref_: Ref,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Read the time remaining on a native timer without cancelling it.
    ReadNativeTimer {
        /// The timer ref to inspect.
        ref_: Ref,
        /// Result channel for the public process-home call.
        ack: ProcessEffectAck,
    },

    /// Evaluate `catch module:function(args)` on a fresh, crash-isolated,
    /// BEAM-visible transient process and route the outcome back through the
    /// off-VM channel alias `alias` (v0.8 C3, the R4 eval helper).
    ///
    /// This is the off-VM `eval` primitive backing [`Node::eval`]. It closes the
    /// three [`Self::ApplyMfa`] gaps the eval design names: the reply routes to a
    /// *channel alias* (not a device-mailbox token), the runner's crash is
    /// captured through the *same* reply route (the scheduler exit arm is the
    /// monitor -- it fires on any exit, normal value or `{'EXIT', Reason}`), and a
    /// *fresh* alias per call means unlimited outstanding evals.
    ///
    /// `alias` is the caller-minted channel-alias ref (the creation-0 `local_ref`
    /// shape, minted off-thread so the caller can also cancel by it). The
    /// [`CompletionSender`](dreamvm_process::CompletionSender) the reply is handed
    /// to cannot ride this `Clone + Eq` wire, so -- exactly as
    /// [`Self::ApplyMfaNative`] hands its one-shot sender off under a token -- the
    /// [`EvalHandle`](crate::EvalHandle) deposits it in the scheduler's eval
    /// registry keyed by `alias` BEFORE pushing this op; the drain pops it back
    /// out, registers the channel alias, and spawns the runner. The reply is
    /// `{Ref, {return, Value}}` or
    /// `{Ref, {raise, Class, Reason, Stacktrace}}`; unlike OTP `catch`, a
    /// legitimate `{'EXIT', _}` return is therefore not confused with a raise.
    Eval {
        /// The caller-minted channel-alias ref: the reply route AND the cancel
        /// key. Correlates to the `CompletionSender` deposited in the eval
        /// registry.
        alias: Ref,
        /// The module to apply, resolved at call time (hot-reload-aware).
        module: Atom,
        /// The function to apply.
        function: Atom,
        /// The args to apply, already DREAM-converted / detached.
        args: Vec<OffHeapTerm>,
    },

    /// Cancel the eval keyed by the channel alias `alias` (v0.8 C3).
    ///
    /// The caller owns the eval timeout: on expiry it pushes this op, and the
    /// drain unregisters the channel alias (a late reply then hits the
    /// unregistered alias and drops silently -- BEAM-faithful reply-to-dead-alias
    /// hygiene) and kills the runner (`exit(runner, kill)`). An abandoned eval
    /// must not run forever -- OTP's `erpc` kills the runner on timeout too
    /// (`erpc.erl` `execute_call` under the `{'DOWN', ..., timeout}` arm).
    ///
    /// Also the cancel path for a timed-out [`Self::Call`]: it unregisters the
    /// same channel-alias registry entry (the `eval_runners` kill step is a no-op
    /// for a call, which spawns no runner).
    CancelEval {
        /// The channel-alias ref the timed-out [`Self::Eval`] / [`Self::Call`]
        /// was keyed by.
        alias: Ref,
    },

    /// Off-VM `gen_call` to an EXISTING process (v0.8 C3, the direct-wire
    /// `Node::call`): register the reply channel alias, then send the
    /// `'$gen_call'` envelope to the server.
    ///
    /// `envelope` is the fully-built `{'$gen_call', {From, [alias | Ref]}, Req}`
    /// term (the OTP 24+ alias From shape). The server answers via its ordinary
    /// `gen:reply` -> the alias-tagged reply routes back through the channel alias
    /// (the `reply_gen_call` local-alias fix) to the off-VM caller. As with
    /// [`Self::Eval`], the [`CompletionSender`](dreamvm_process::CompletionSender)
    /// cannot ride this `Clone + Eq` wire, so the
    /// [`EvalHandle`](crate::EvalHandle) deposits it in the eval registry keyed by
    /// `alias` BEFORE pushing this op; the drain pops it back out and registers
    /// the channel alias. The caller owns the timeout via [`Self::CancelEval`].
    Call {
        /// The caller-minted channel-alias ref: the reply route AND the cancel
        /// key (correlates to the deposited `CompletionSender`).
        alias: Ref,
        /// The synthetic off-VM caller pid used as the `HostOp::Send` origin (the
        /// envelope's inner `From` pid; the alias carries the reply route, so this
        /// pid is only the send origin, never a reply target).
        from: Pid,
        /// Where the `'$gen_call'` envelope is delivered (the resolved server).
        dest: SendDest,
        /// The fully-built `{'$gen_call', {From, [alias | Ref]}, Req}` term.
        envelope: OffHeapTerm,
    },

    /// Ordered marker on the external-ingress lane. The scheduler defers the
    /// acknowledgement until the whole host-op pass has drained, so every op
    /// accepted before this marker is applied before the waiter proceeds.
    QuiescenceFence {
        /// One-shot acknowledgement shared with the runtime boundary waiter.
        ack: QuiescenceAck,
    },
}

/// The target of a [`HostOp::Monitor`]: a pid or a local registered name.
///
/// Mirrors `erly_symbols::MonitorTarget` (which is intentionally local-only --
/// remote named monitoring is a distribution-layer concern off the seam), kept
/// as its own enum here so the C2 drain matches on a `HostOp`-local type rather
/// than reaching into `erly-symbols` at the drain site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorTarget {
    /// A pid (local or remote -- the pid carries its node).
    Pid(Pid),
    /// A local registered name.
    Name(Atom),
}

/// The accept/refuse decision for a [`HostOp::SpawnReply`].
///
/// Mirrors `erly_node_substrate::SpawnResponse` in a `HostOp`-local shape (the
/// canonical identity types only, no erly-side wrapper), so the C2 drain maps
/// it onto the SPAWN_REPLY dispatch DREAM already does for erpc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnReplyResponse {
    /// Accepted: here is the freshly-spawned local pid.
    Accepted {
        /// The spawned pid.
        pid: Pid,
    },
    /// Refused with this reason atom (e.g. `system_limit`, `badopt`).
    Refused {
        /// The refuse reason atom.
        reason: Atom,
    },
}

#[cfg(test)]
mod tests {
    use super::{ProcessEffectAck, ProcessEffectOutcome, QuiescenceAck};
    use std::time::Duration;

    #[test]
    fn quiescence_wait_reports_a_dropped_scheduler_marker() {
        let waiter = QuiescenceAck::new();
        let marker = waiter.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(waiter.wait()).unwrap());

        drop(marker);

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(false),
            "a stopped scheduler must not strand the quiescence waiter"
        );
    }

    #[test]
    fn quiescence_wait_reports_an_acknowledged_marker() {
        let waiter = QuiescenceAck::new();
        let marker = waiter.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(waiter.wait()).unwrap());

        marker.acknowledge();

        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
    }

    #[test]
    fn process_effect_ack_delivers_the_scheduler_outcome() {
        let (ack, rx) = ProcessEffectAck::channel();
        ack.complete(Ok(ProcessEffectOutcome::Demonitored(true)));
        assert_eq!(
            rx.blocking_recv(),
            Ok(Ok(ProcessEffectOutcome::Demonitored(true)))
        );
    }

    #[test]
    fn dropping_a_process_effect_ack_closes_the_waiter() {
        let (ack, rx) = ProcessEffectAck::channel();
        drop(ack);
        assert!(
            rx.blocking_recv().is_err(),
            "a stopped scheduler must not strand a lifecycle caller"
        );
    }
}
