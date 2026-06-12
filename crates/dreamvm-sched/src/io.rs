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

use std::sync::Arc;
use std::sync::mpsc::{Receiver as MpscReceiver, Sender as MpscSender};

use dreamvm_node_substrate::HostOp;
use dreamvm_port::PortTable;
use dreamvm_resources::{DistInbox, DistInboxReceiver, DistInboxSender};

use crate::NoprocReply;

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
    pub fn new() -> Self {
        let (dist_inbox_tx, dist_inbox_rx) = DistInbox::new();
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        Self {
            port_table: PortTable::new(),
            dist_inbox_tx,
            dist_inbox_rx,
            dist_inbox_notify: Arc::new(tokio::sync::Notify::new()),
            host_op_tx,
            host_op_rx,
            pending_dist_replies: Vec::new(),
            pending_halt: None,
            halt_drain: None,
        }
    }
}

impl Default for SchedulerIo {
    fn default() -> Self {
        Self::new()
    }
}
