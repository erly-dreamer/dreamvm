//! Per-scheduler I/O glue -- `SchedulerIo`.
//!
//! Groups the state that belongs to the scheduler's I/O surface rather than
//! the run loop or the VM environment:
//!
//! - `port_table`: the port ownership registry.
//! - `dist_inbox_tx` / `dist_inbox_rx`: the dist-to-scheduler event channel.
//! - `dist_inbox_notify`: the wake signal for the daemon's idle select.
//! - `host_op_tx` / `host_op_rx`: the erly-host-to-scheduler `HostOp` effect
//!   channel (ADR 0015 C2).
//! - `pending_dist_replies`: pending `DOP_MONITOR_P_EXIT(noproc)` wire replies.
//! - `pending_halt`: pending halt code from `init:stop/{0,1}` or `init:reboot/0`.
//!
//! At v0.6 the dist inbox is per-scheduler (one consumer drains it; multi-
//! scheduler means N inboxes). `port_table` is also per-scheduler for now;
//! the port-migration design for multi-scheduler is deferred to the
//! multi-scheduler pass. See `docs/design/sched-decomposition.md` Phase 5.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver as MpscReceiver, Sender as MpscSender};

use dreamvm_node_substrate::{EvalPending, HostOp, NativeApplyPending, SubstrateQuery};
use dreamvm_port::PortTable;
use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, Receiver as CrossSchedReceiver, Sender as CrossSchedSender,
};
use dreamvm_resources::{DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_rust_process::DriveRustProcess;
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};

use crate::NoprocReply;

/// Buffer bound for the external-ingress `HostOp` lane (v0.8 A4 / substrate R2).
///
/// The six trusted first-party hosts push onto the *unbounded* `std::sync::mpsc`
/// lane ([`SchedulerIo::host_op_tx`]): they are compiled-in, self-throttling,
/// and emit a bounded number of ops per served request, so unbounded growth is
/// not a failure mode for them. An *external* off-VM producer (a `Node` handle
/// over the v0.8 interop boundary, C3) is NOT trusted to self-throttle -- a
/// runaway external caller must feel backpressure rather than grow VM memory
/// without bound. Its ops therefore ride a *bounded* `tokio::sync::mpsc` lane
/// ([`SchedulerIo::host_op_bounded_tx`]): a full buffer makes the async sender
/// AWAIT (`Sender::send().await`; it never blocks a scheduler thread and never
/// drops), and the same slot-boundary drain frees capacity every slot.
///
/// This value does double duty as the bound on BOTH axes an untrusted producer
/// could push against:
///
/// - **Memory:** it is the channel's buffer capacity. A producer past the bound
///   awaits rather than growing VM memory.
/// - **Slot time:** it is also the per-pass drain cap (`drain_both_host_op_lanes`).
///   Since an awaiting `send().await` completes the instant the drain frees a
///   permit, an uncapped drain-to-empty would let a fast producer refill as fast
///   as it drains and extend a single slot without bound. Capping the external
///   lane at one buffer-full per pass keeps a slot's external-ingress work
///   bounded; leftover stays buffered for the next slot.
///
/// 1024 is a burst absorber, not a tuning knob: the drain runs at every slot
/// boundary (sub-millisecond under load), so the steady state keeps the buffer
/// near empty and the bound only caps a burst that outruns a single drain. It
/// is a hard default here, deliberately NOT a config surface -- the knob lands
/// with its C3 consumer if measurement ever shows one is wanted.
pub const EXTERNAL_INGRESS_BOUND: usize = 1024;

/// I/O glue bundled out of the `Scheduler` god-object.
///
/// Holds the per-scheduler I/O-facing state: the port table, the dist inbox
/// channel pair, the idle-wake notify, pending noproc wire replies, and the
/// pending halt code. All of these are per-scheduler at v0.6 and stay so
/// under multi-scheduler (each scheduler gets its own inbox; ports migrate
/// with their owning process in a future pass).
///
/// See `docs/design/sched-decomposition.md` Phase 5.
pub struct SchedulerIo {
    /// Port ownership registry (post-mortem #4).
    ///
    /// Tracks which ports are owned by which process. When a process exits,
    /// `run_one` closes any ports it owns via
    /// `port_table.close_ports_for_owner`. The scheduler holds the
    /// authoritative `PortTable`; callers that need to open ports obtain a
    /// `&mut PortTable` via `Scheduler::port_table_mut()`.
    pub port_table: PortTable,

    /// Dist-to-scheduler event inbox -- producer half (task #5 chunk 3).
    ///
    /// The dist coordinator clones this sender and pushes [`dreamvm_resources::DistEvent`]s
    /// onto it without touching the `ProcessTable`. The scheduler drains the
    /// receiver at slot entry via `drain_dist_inbox`. The sender is exposed
    /// via `Scheduler::dist_inbox_sender`; callers clone it to fan out events
    /// from multiple dist threads to the single scheduler consumer.
    pub dist_inbox_tx: DistInboxSender,

    /// Dist-to-scheduler event inbox -- consumer half (task #5 chunk 3).
    ///
    /// Drained at slot entry by `drain_dist_inbox`, before `pool.dequeue`.
    /// Never blocks (uses `std::mem::take` under the lock).
    pub dist_inbox_rx: DistInboxReceiver,

    /// Wake signal for the daemon's idle select (task #5 chunk 5).
    ///
    /// Callers (specifically the daemon loop) that push events onto the
    /// dist inbox signal this `Notify` so the idle wait unblocks immediately
    /// rather than waiting up to 5 s for the safety-net timeout to fire.
    /// `notify_one` stores a permit, so a push that arrives before the
    /// awaiter arms still wakes it on the next `.notified()` call.
    ///
    /// Exposed via `Scheduler::dist_inbox_notify`. Lives in the scheduler
    /// (layer 7) so `dreamvm-resources` (layer 5) stays sans-IO per ADR 0002.
    pub dist_inbox_notify: Arc<tokio::sync::Notify>,

    /// HostOp-to-scheduler effect channel -- producer half (ADR 0015 C2).
    ///
    /// The erly host drive task (built in C3) constructs a
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] around a clone of this
    /// sender, then pushes a typed [`HostOp`] for every state-mutating
    /// `NodeSubstrate` op (`reply_gen_call`, `send`, `register`, `monitor`,
    /// ...). The scheduler drains the receiver at slot entry via
    /// `drain_host_ops`, applying each op under its `&mut ProcessTable`. This
    /// mirrors `dist_inbox_tx`: the host task feeds the channel off-thread, the
    /// scheduler is the sole consumer that touches the table.
    ///
    /// Exposed via `Scheduler::host_op_sender`; callers clone it. Held here so
    /// the receiver outlives every host task -- a closed receiver is what
    /// surfaces `SubstrateError::ChannelClosed` to a host pushing after
    /// scheduler shutdown.
    pub host_op_tx: MpscSender<HostOp>,

    /// HostOp-to-scheduler effect channel -- consumer half (ADR 0015 C2).
    ///
    /// Drained at slot entry by `drain_host_ops`, ordered alongside
    /// `drain_dist_inbox`. Non-blocking: `try_recv` returns immediately when
    /// the channel is empty, which is every current test (no host drives it
    /// until C3), so behaviour is byte-identical at N=1.
    pub host_op_rx: MpscReceiver<HostOp>,

    /// External-ingress `HostOp` lane -- producer half (v0.8 A4 / substrate R2).
    ///
    /// The BOUNDED sibling of `host_op_tx`, handed to an OFF-VM / external
    /// producer (the v0.8 `Node` handle, C3) that cannot be trusted to
    /// self-throttle. A runaway producer AWAITS on a full buffer
    /// (`Sender::send().await`) instead of growing VM memory, while the six
    /// compiled-in first-party hosts keep the unbounded `host_op_tx`. The bound
    /// is `EXTERNAL_INGRESS_BOUND`; see it for the trust rationale.
    ///
    /// Exposed via `Scheduler::host_op_bounded_sender`, which latches
    /// `external_ingress_active` on so the drain only inspects this lane once an
    /// external producer exists.
    pub host_op_bounded_tx: tokio::sync::mpsc::Sender<HostOp>,

    /// External-ingress `HostOp` lane -- consumer half (v0.8 A4 / substrate R2).
    ///
    /// Drained by the SAME `drain_host_ops` pass as `host_op_rx`, round-robined
    /// with it so neither lane starves within a slot. `try_recv` is non-blocking
    /// and needs no tokio runtime, so it is sound under the no-runtime boot-eval
    /// mode too. Held here so the receiver outlives every external producer; a
    /// producer pushing after scheduler shutdown gets the closed-channel error.
    pub host_op_bounded_rx: tokio::sync::mpsc::Receiver<HostOp>,

    /// Whether any external-ingress sender has been handed out (v0.8 A4).
    ///
    /// Latched on (false -> true, monotonic) by
    /// `Scheduler::host_op_bounded_sender` the first time an external producer
    /// is wired. `drain_host_ops` gates its inspection of the bounded lane on
    /// this: until an external producer exists the bounded lane is provably
    /// empty, so a first-party-only node -- and every compute row -- pays a
    /// single relaxed atomic load and nothing more (the empty-drain-gate
    /// discipline, cf. `SocketDeliveryRegistry`'s registered-count gate).
    pub external_ingress_active: AtomicBool,

    /// Whether a producer can queue a `HostOp` while the scheduler is parked.
    ///
    /// Latched on when either trusted host ingress or bounded external ingress
    /// is handed out. The idle path uses it to avoid selecting on an otherwise
    /// unreachable notify in compute-only schedulers.
    pub host_op_notify_active: AtomicBool,

    /// Fence acknowledgements observed during the current host-op pass. They
    /// fire only after both ingress lanes have completed that pass.
    pub pending_quiescence_acks: Vec<dreamvm_node_substrate::QuiescenceAck>,

    /// Authoritative-read query channel -- producer half (ADR 0015 C10).
    ///
    /// The mirror of `host_op_tx` for the request/reply direction: a host that
    /// needs an authoritative `is_process_alive` / `whereis` for an arbitrary
    /// pid/name (the global host) builds its
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] with a clone of this sender
    /// (via `Scheduler::substrate_query_sender`), pushes a [`SubstrateQuery`]
    /// carrying a one-shot reply, and blocks on the reply. The scheduler drains
    /// the receiver at slot entry via `drain_substrate_queries`, answering each
    /// under its `&mut ProcessTable`. The file / code / io hosts never use it
    /// (they answer reads from the Tx snapshot), so the channel stays empty for
    /// them and the drain is a no-op.
    ///
    /// Held here so the receiver outlives every host task; a host querying after
    /// scheduler shutdown gets the closed-channel error and degrades to the
    /// conservative answer (alive / unresolved).
    pub query_tx: MpscSender<SubstrateQuery>,

    /// Authoritative-read query channel -- consumer half (ADR 0015 C10).
    ///
    /// Drained at slot entry by `drain_substrate_queries`, ordered alongside
    /// `drain_host_ops`. Non-blocking: `try_recv` returns immediately on an
    /// empty channel (every slot until a query host drives it). Each query is
    /// answered by reading the `ProcessTable` and replying over the query's
    /// one-shot `Sender`.
    pub query_rx: MpscReceiver<SubstrateQuery>,

    /// Runtime child-spawn request channel -- producer half (v0.8 C1 supervisor
    /// seam). A tokio-hosted supervisor pushes a
    /// [`crate::SpawnChildRequest`] (a `&mut Scheduler` factory + a one-shot
    /// reply) via `Scheduler::spawn_child_sender` and blocks on the reply for the
    /// spawned child's pid. Held here so the receiver outlives every supervisor
    /// task. The sibling of `query_tx` for the one host action that needs
    /// `&mut Scheduler` (spawning a real child) rather than a table read.
    pub spawn_child_tx: MpscSender<crate::SpawnChildRequest>,

    /// Runtime child-spawn request channel -- consumer half (v0.8 C1). Drained
    /// at slot entry by `drain_spawn_child_requests`, ordered alongside
    /// `drain_substrate_queries`. Non-blocking `try_recv`; empty for every node
    /// without a Rust supervisor, so the drain is a no-op there.
    pub spawn_child_rx: MpscReceiver<crate::SpawnChildRequest>,

    /// Cross-scheduler signal inbox -- producer half (multi-scheduler R2).
    ///
    /// A sibling scheduler routing a send/signal to a pid *this* scheduler owns
    /// holds a clone of this sender (via [`crate::Scheduler::cross_sched_inbox_sender`])
    /// and pushes a [`CrossSchedSignal`] onto it. The scheduler drains the
    /// receiver at slot entry via `drain_scheduler_inbox`, applying each signal
    /// into its `&mut ProcessTable`. This is the H4 keystone transport (ADR 0014
    /// /  `docs/design/multi-scheduler-runtime.md`), generalising the dist-inbox
    /// pattern (`dist_inbox_tx`/`rx` above) to cross-scheduler delivery.
    ///
    /// The sender is held so the receiver outlives every sibling; at N=1 nothing
    /// clones it (no sibling exists) and the inbox is always empty, so the drain
    /// is a no-op and behaviour is byte-identical.
    pub sched_inbox_tx: CrossSchedSender<CrossSchedSignal>,

    /// Cross-scheduler signal inbox -- consumer half (multi-scheduler R2).
    ///
    /// Drained at slot entry by `drain_scheduler_inbox`, ordered alongside
    /// `drain_dist_inbox` / `drain_host_ops` and before `pool.dequeue`.
    /// Non-blocking: `drain` is a single lock + `std::mem::take`, returning an
    /// empty `Vec` when nothing is queued -- every slot at N=1.
    pub sched_inbox_rx: CrossSchedReceiver<CrossSchedSignal>,

    /// Wake signal for the daemon's idle select when a cross-scheduler signal
    /// arrives (multi-scheduler R2). Mirrors `dist_inbox_notify`: a sibling that
    /// enqueues onto `sched_inbox_tx` signals this `Notify` so an idle target
    /// scheduler unblocks and drains. At N=1 nothing signals it.
    pub sched_inbox_notify: Arc<tokio::sync::Notify>,

    /// Wake signal for an idle scheduler when a socket reader task pushes an
    /// active-mode [`dreamvm_resources::socket_delivery::SocketMessage`].
    ///
    /// Mirrors `dist_inbox_notify` / `port_table.data_notify()`: the scheduler
    /// installs a closure poking this `Notify` into the per-VM socket-delivery
    /// registry's waker list (via `Scheduler::register_socket_delivery_waker`).
    /// A reader task (on a tokio reactor thread) that pushes a `SocketMessage`
    /// fires that closure, so a scheduler parked in `park_for_io` / the daemon
    /// idle-select unblocks and drains the delivery within one loop trip rather
    /// than waiting out its bounded re-poll.
    ///
    /// This closes the active-mode delivery wakeup seam: without it, a buffered
    /// socket read landing while the scheduler is idle sits undelivered until the
    /// next re-poll, stalling timing-sensitive `{active, once}` protocols (ssh
    /// handshakes). `notify_one` stores a permit, so a push arriving before the
    /// idle select arms still wakes it on the next `.notified()` call.
    ///
    /// Lives in the scheduler (layer 7) so `dreamvm-resources` (layer 5) stays
    /// sans-IO per ADR 0002; the registry holds only a type-erased `Fn()`.
    pub socket_delivery_notify: Arc<tokio::sync::Notify>,

    /// Pending `DOP_MONITOR_P_EXIT(noproc)` replies (Q1, chunk 4a).
    ///
    /// Accumulated by `Scheduler::apply_dist_events` when a
    /// `DistEvent::MonitorP` arrives for a non-existent local pid. OTP
    /// requires an immediate noproc reply so the remote `erlang:monitor/2`
    /// resolves to `{'DOWN', Ref, process, Pid, noproc}` instead of hanging.
    ///
    /// The scheduler cannot write to the wire (no socket handle at layer 7);
    /// the daemon drains this queue once per loop iteration via
    /// `Scheduler::take_pending_dist_replies` and routes each entry through
    /// `DreamNode::send_monitor_p_exit_noproc`.
    pub pending_dist_replies: Vec<NoprocReply>,

    /// Pending halt code from `init:stop/{0,1}` or `init:reboot/0`.
    ///
    /// Set by the `dispatch_init` intercept (via `ProcessBifCtx::halt_request`)
    /// when a BEAM process calls one of the init shutdown functions. Drained by
    /// `run_one` after each slot into [`SchedulerIo::halt_drain`]; the halt
    /// surfaces as `RunResult::HaltRequested(code)` once the run queue
    /// empties (or the drain's slot budget expires).
    ///
    /// Convention: `>= 0` = exit code; `-1` = reboot requested.
    pub pending_halt: Option<i32>,

    /// Armed halt waiting for the run queue to drain.
    ///
    /// OTP's `init:stop/0` is asynchronous (`init.erl`: `init ! {stop,stop}`,
    /// returns `ok` immediately) and the actual halt sits behind init's
    /// orderly shutdown walk -- many scheduling rounds in which every
    /// already-runnable process gets its slots. The observable consequence:
    /// the shell's synchronous io round-trip after `q().` always completes
    /// (the `ok` echo and next prompt reach the tty) before the VM exits.
    /// Surfacing the halt at the requesting slot's boundary preempted that
    /// io, so the REPL's `q().` printed nothing.
    ///
    /// `slots_left` bounds the drain so a busy-looping process cannot
    /// postpone the halt forever (OTP guarantees the halt via force-kill in
    /// `shutdown_pids`).
    pub halt_drain: Option<HaltDrain>,

    /// Supervised erly hosts the scheduler drives each slot (ADR 0015 host seam).
    ///
    /// Each entry is a `RustProcessHost<T>` erased to [`DriveRustProcess`]: the
    /// `file_server_2` file host, the global name server, an io device, and so
    /// on. `run_one` calls `drive` on each one (ordered alongside
    /// `drain_host_ops`) so a `'$gen_call'` envelope a DREAM caller enqueued
    /// into the host's `ProcessTable` mailbox is forwarded to the host -- the
    /// missing half that lets `file_server_2` actually serve calls under the
    /// scheduler's normal run loop, not just in a hand-driven integration test.
    ///
    /// Empty for every scheduler that installs no host (every current test but
    /// the host-seam ones), so the per-slot drive is a no-op and behaviour is
    /// byte-identical. Closed hosts (the process exited) are reaped from the
    /// vector by `run_one`.
    pub rust_hosts: Vec<Box<dyn DriveRustProcess>>,

    /// Pending apply-result routes (the VM-apply trampoline), keyed on the
    /// transient applier pid.
    ///
    /// `HostOp::ApplyMfa` (KA-3 file device) and `HostOp::ApplyMfaNative` (the
    /// native-callback-into-BEAM primitive) both spawn a transient process to
    /// evaluate one `catch module:function(args)` and record a route here. When
    /// `run_one` retires the transient (normally or via a raise) it consumes the
    /// matching route and delivers the captured outcome (the return value, or
    /// `{'EXIT', Reason}` on a raise -- OTP `catch`) to the route's sink: a
    /// device pid's mailbox (file device), or a native caller's one-shot channel
    /// (native callback). Empty for every scheduler that serves neither, so the
    /// per-exit lookup is a single `is_empty` short-circuit and behaviour is
    /// byte-identical.
    pub apply_result_routes: HashMap<ErlPid, ApplyResultRoute>,

    /// One-shot senders a native caller deposited while awaiting a
    /// `HostOp::ApplyMfaNative`, keyed on the request `token`.
    ///
    /// The [`NativeCallbackHandle`](crate::NativeCallbackHandle) inserts a
    /// sender here BEFORE pushing the `ApplyMfaNative` op; the drain pops it back
    /// out (a one-shot sender cannot ride the `Clone + Eq` `HostOp` wire enum, so
    /// `token` is the indirection) and moves it into an
    /// `ApplyResultRoute::Native`. Shared `Arc` so the handle (which may run on
    /// any tokio thread) and the scheduler thread both reach it. Empty for every
    /// scheduler with no native-callback consumer.
    pub native_apply_pending: NativeApplyPending,

    /// Shared monotonic token counter for the native-callback handles this
    /// scheduler hands out. Every `Scheduler::native_callback_handle` clone --
    /// the epmd consumer, an `erl_tracer`, the per-slot `sni_fun` handle --
    /// shares this one `Arc` so their tokens never collide in the single
    /// [`SchedulerIo::native_apply_pending`] map. Threaded into
    /// [`NativeCallbackHandle::new`](dreamvm_node_substrate::NativeCallbackHandle::new).
    pub native_apply_token: Arc<std::sync::atomic::AtomicU64>,

    /// Reply senders an off-VM eval caller (`Node::eval`) deposited while
    /// awaiting a [`HostOp::Eval`], keyed on the caller-minted channel-alias ref.
    ///
    /// The [`EvalHandle`](dreamvm_node_substrate::EvalHandle) inserts a
    /// `CompletionSender` here BEFORE pushing the `Eval` op; the drain pops it
    /// back out (a boxed `FnOnce` sender cannot ride the `Clone + Eq` `HostOp`
    /// wire, so the alias ref is the indirection) and registers it as a channel
    /// alias. Shared `Arc` so the off-VM handle and the scheduler thread both
    /// reach it. Empty for every scheduler with no eval consumer.
    pub eval_pending: EvalPending,

    /// The transient runner pid backing each in-flight eval, keyed by its
    /// channel-alias ref, so [`HostOp::CancelEval`] can kill the runner by alias
    /// (`exit(runner, kill)`). Populated when the eval runner is spawned, cleared
    /// on the runner's exit (normal completion) or on cancel. Empty for every
    /// scheduler with no in-flight eval.
    pub eval_runners: HashMap<ErlRef, ErlPid>,

    /// The idle-wake signal a host-op producer pokes after queueing work.
    ///
    /// Shared by the trusted host-effect lane and bounded external ingress, so
    /// replies produced by off-slot host callbacks wake a parked scheduler just
    /// as calls arriving through `Node` do. `Notify` coalesces concurrent sends.
    pub host_op_notify: Arc<tokio::sync::Notify>,
}

/// A one-shot route recorded when a transient applier is spawned: on the
/// applier's exit, its outcome (return value, or `{'EXIT', Reason}` on a raise)
/// is delivered to the route's sink.
pub enum ApplyResultRoute {
    /// KA-3 file-device `get_until`: deliver `{'$file_io_apply_result', token,
    /// Result}` into `device_pid`'s mailbox; the `FileDeviceDriver` picks it up
    /// next slot and resumes the suspended device loop.
    Device {
        /// The device pid awaiting the apply-result.
        device_pid: ErlPid,
        /// The `get_until` token correlating the result to the suspended request.
        token: u64,
    },
    /// Native-callback-into-BEAM: ETF-encode the outcome and send it down the
    /// native caller's one-shot channel. The caller `await`s the receiver off
    /// the scheduler thread.
    Native {
        /// The one-shot sender the native caller awaits.
        reply: tokio::sync::oneshot::Sender<erly_etf::Term>,
    },
    /// Fiber `global` / `via` destination resolution. The transient applier
    /// runs the registry's `whereis_name/1`; this payload retains the original
    /// operation until its pid result is available.
    FiberResolver(Box<FiberResolverPayload>),
    /// Custom `erl_tracer` module `enabled/3` stage: this route is the outcome
    /// of a `Module:enabled(Tag, State, Tracee)` transient applier. When it
    /// returns the atom `trace`, the scheduler spawns the follow-on
    /// `Module:trace(Tag, State, Tracee, TraceTerm, Opts)` applier; `discard`
    /// (or any non-atom / raised outcome) drops the event; `remove` untraces the
    /// tracee. The follow-on payload rides as ETF (`Send`, heap-independent)
    /// because the enabled applier resolves on a later slot.
    ModuleTraceEnabled(Box<ModuleTracePayload>),
    /// A transient applier whose outcome is intentionally ignored: the
    /// `erl_tracer` `trace/5` callback returns `ok`, which OTP discards.
    Discard,
    /// Off-VM `eval` ([`HostOp::Eval`]): route the runner's tagged return or
    /// raised-exception outcome through the channel alias `alias` to the waiting
    /// off-VM caller. Delivering it takes (and thereby unregisters) the channel
    /// alias, so a late reply after a cancel drops silently. `alias` also keys
    /// the [`SchedulerIo::eval_runners`] bookkeeping cleared here.
    EvalAlias {
        /// The channel-alias ref the reply routes through AND the eval was keyed
        /// by (`{Ref, Outcome}`'s `Ref`, and the `eval_runners` key).
        alias: ErlRef,
    },
}

/// A fiber operation waiting for a BEAM destination resolver callback.
pub struct FiberResolverPayload {
    /// The fiber whose trap must be resumed.
    pub fiber: ErlPid,
    /// The send or call to continue after resolution.
    pub operation: FiberResolvedOperation,
}

/// Continuation carried across a fiber's `whereis_name/1` callback.
pub enum FiberResolvedOperation {
    /// Route one fire-and-forget message to the resolved pid.
    Send {
        /// Detached message retained across callback slots.
        msg: dreamvm_term::OffHeapTerm,
    },
    /// Start the existing monitored gen_call path against the resolved pid.
    Call {
        /// Detached request retained across callback slots.
        req: dreamvm_term::OffHeapTerm,
        /// Relative reply timeout, started when the resolver completes.
        deadline_ms: Option<u64>,
    },
}

/// The follow-on payload carried by [`ApplyResultRoute::ModuleTraceEnabled`]:
/// everything needed to spawn `Module:trace/5` once `enabled/3` returns
/// `trace`. Terms are ETF-encoded so the payload is `Send` and survives the
/// slots between the enabled spawn and its resolution.
pub struct ModuleTracePayload {
    /// The tracer module (implements `enabled/3` + `trace/5`).
    pub module: erly_symbols::Atom,
    /// The traced process, needed to honor an `enabled/3` -> `remove` verdict.
    pub tracee: ErlPid,
    /// `TracerState` (`argv[1]`).
    pub state: erly_etf::Term,
    /// Trace tag (`argv[0]`).
    pub tag: erly_etf::Term,
    /// `TraceTerm` (`argv[3]` of `trace/5`).
    pub term: erly_etf::Term,
    /// `Opts` map (`argv[4]` of `trace/5`).
    pub opts: erly_etf::Term,
}

/// An `init:stop`-requested halt draining toward quiescence.
#[derive(Debug, Clone, Copy)]
pub struct HaltDrain {
    /// The halt code (`>= 0` = exit code; `-1` = reboot requested).
    pub code: i32,
    /// Remaining slot budget before the halt surfaces unconditionally.
    pub slots_left: u32,
}

impl SchedulerIo {
    /// Construct a `SchedulerIo` with fresh channel halves and empty queues.
    pub fn new(
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Self {
        let (dist_inbox_tx, dist_inbox_rx) = DistInbox::new();
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        let (host_op_bounded_tx, host_op_bounded_rx) =
            tokio::sync::mpsc::channel(EXTERNAL_INGRESS_BOUND);
        let (query_tx, query_rx) = std::sync::mpsc::channel();
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();
        let (sched_inbox_tx, sched_inbox_rx) = Channel::<CrossSchedSignal>::new();
        Self {
            port_table: PortTable::with_vm_resources(io_accounting, environment),
            dist_inbox_tx,
            dist_inbox_rx,
            dist_inbox_notify: Arc::new(tokio::sync::Notify::new()),
            host_op_tx,
            host_op_rx,
            host_op_bounded_tx,
            host_op_bounded_rx,
            external_ingress_active: AtomicBool::new(false),
            host_op_notify_active: AtomicBool::new(false),
            pending_quiescence_acks: Vec::new(),
            query_tx,
            query_rx,
            spawn_child_tx,
            spawn_child_rx,
            sched_inbox_tx,
            sched_inbox_rx,
            sched_inbox_notify: Arc::new(tokio::sync::Notify::new()),
            socket_delivery_notify: Arc::new(tokio::sync::Notify::new()),
            pending_dist_replies: Vec::new(),
            pending_halt: None,
            halt_drain: None,
            rust_hosts: Vec::new(),
            apply_result_routes: HashMap::new(),
            native_apply_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            native_apply_token: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            eval_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            eval_runners: HashMap::new(),
            host_op_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Raw-pointer read of the cross-scheduler / host-op / halt-drain quietness
    /// for the JIT native-resume probe (#25). Reads ONLY the fields a running
    /// process's `ProcessBifCtx` does NOT `&mut`-borrow -- the two inbox
    /// receivers, the rust-host list, the apply-result routes, and the halt
    /// drain -- via narrow `addr_of!` projections, never forming a
    /// `&SchedulerIo` that would overlap the ctx's `&mut self.io.port_table` /
    /// `&mut self.io.pending_halt`. The receivers are MPSC-safe to probe
    /// concurrently with sibling senders; the other three are written only by
    /// the owning scheduler thread.
    ///
    /// Returns `true` when all of them are idle.
    ///
    /// # Safety
    /// `this` must point at a live `SchedulerIo` owned by the CURRENT thread,
    /// called while that thread is blocked inside a native region (so
    /// `port_table` / `pending_halt` are the only `&mut`-borrowed fields).
    /// Upheld by [`dreamvm_interp::FastResumeProbe`]'s install contract.
    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn cross_sched_quiet_raw(this: *const Self) -> bool {
        use std::ptr::addr_of;
        // SAFETY: every projected field is disjoint from `port_table` /
        // `pending_halt` (the ctx's `&mut` aliases); each read forms a `&Field`,
        // never a `&SchedulerIo`.
        unsafe {
            (*addr_of!((*this).sched_inbox_rx)).is_empty()
                && (*addr_of!((*this).dist_inbox_rx)).is_empty()
                && (*addr_of!((*this).rust_hosts)).is_empty()
                && (*addr_of!((*this).apply_result_routes)).is_empty()
                && (*addr_of!((*this).halt_drain)).is_none()
        }
    }
}
