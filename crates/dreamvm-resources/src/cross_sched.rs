//! Cross-scheduler signal transport: [`CrossSchedSignal`] and its MPSC
//! [`Channel`].
//!
//! # What this is
//!
//! `ProcessTable` is per-scheduler:
//! scheduler A owns the `HashMap<ErlPid, Process>` for the processes *it* runs.
//! A send/signal targeting a pid owned by scheduler B cannot reach B's table
//! directly (`&mut self` single-owner). The mechanism is a per-scheduler MPSC
//! inbox carrying [`CrossSchedSignal`] values to the owning scheduler, drained
//! at slot boundaries. The scheduler set supplies the residency-aware routing
//! policy, including migration overrides.
//!
//! # Layer placement (why here, not in `dreamvm-sched`)
//!
//! This is the *same* placement decision as [`crate::dist_inbox`]:
//! `dreamvm-resources` (layer 5) is the lowest layer both the cross-scheduler
//! payload's producers (BIFs at layer 6, the scheduler at layer 7, tokio I/O
//! tasks) and its single consumer (the owning scheduler) already reach down to.
//! `DistEvent`/`DistInbox` live here for exactly this reason -- a cross-thread
//! payload carried by detached terms plus `Pid`/`Ref` identities (layer 4) with
//! no upward edge.
//!
//! It also keeps the transport **loom-buildable**: `dreamvm-sched` transitively
//! depends on `tokio::net` (via `dreamvm-bif-inet`/`-ssl`/`-port`), and
//! `tokio/src/net/mod.rs` is `#![cfg(not(loom))]` -- so the whole `dreamvm-sched`
//! crate cannot compile under `RUSTFLAGS="--cfg loom"`. `dreamvm-resources` has
//! no tokio dependency, so its loom suite (`tests/loom_*.rs`) compiles cleanly;
//! the cross-scheduler-inbox harness joins the existing socket-delivery one
//! here. `dreamvm-sched` re-exports `CrossSchedSignal` and `Channel` so callers
//! see one scheduler-facing routing surface.
//!
//! # Sans-IO
//!
//! Stays within the layer-5 sans-IO constraint (ADR 0002): `std::sync::Mutex`
//! and `Arc` only under the normal build, loom's model-checked equivalents under
//! `cfg(loom)`. No tokio, no `.await`.

use dreamvm_term::{OffHeapTerm, Pid, Ref, Term};

#[cfg(not(loom))]
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicUsize, Ordering},
};

// Under `cfg(loom)` the `Mutex`/`Arc`/`RwLock`/atomics are loom's model-checked
// equivalents so the loom harness explores every lock/unlock interleaving. The
// production build uses `std::sync`. Mirrors `crate::socket_delivery`'s loom
// pattern.
#[cfg(loom)]
use loom::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicUsize, Ordering},
};

/// The seq_trace message-token a cross-scheduler [`CrossSchedSignal::Send`]
/// carries, in the layer-4 transport shape.
///
/// OTP models a message's token (`ERL_MESSAGE_TOKEN`, `erl_message.h`) as one of
/// three states -- `am_undefined` (PRESERVE the receiver's active token on
/// receive), `NIL` (RESET it to `[]`), or a live 5-tuple (INSTALL it) -- and
/// `remove_message` branches on that state. `dreamvm-process`'s `MsgToken` is the
/// runtime (layer-6) form of exactly those three states.
///
/// This enum is the layer-4 TRANSPORT projection of that three-state token, so
/// the cross-scheduler envelope can carry it without depending on the layer-6
/// `MsgToken` (which would invert the layer DAG). It mirrors the established
/// idiom where [`CrossSchedSignal::Exit`] carries a detached term reason and the
/// drain converts it to the layer-6 `ExitReason`: `dreamvm-process` converts
/// `MsgToken` <-> `StagedToken` at the process boundary. The `Install` payload is
/// the token's canonical 5-tuple wire term (the same form `DOP_SEND_TT` carries),
/// off-heap-detached like every other cross-scheduler `Term`.
///
/// The prior envelope carried NO token at all, so a cross-scheduler user send
/// dropped the sender's token entirely and the receiver PRESERVED -- diverging
/// from the resident `N = 1` path, which RESETS a tokenless user send and
/// INSTALLS an active one. This carrier closes that seam.
#[derive(Debug, Clone)]
pub enum StagedToken {
    /// `am_undefined`: preserve the receiver's active token on receive. The
    /// system-delivery default.
    Preserve,
    /// `NIL`: reset the receiver's active token to `[]` on receive. A tokenless
    /// USER send (`!` / `erlang:send`) crossing the scheduler seam.
    Reset,
    /// A live 5-tuple wire token: install it (and emit the RECEIVE event) on
    /// receive. Carried as its canonical `{Flags, Label, Serial, Sender, LastCnt}`
    /// term, off-heap-detached for the thread hop.
    Install(OffHeapTerm),
}

/// A signal destined for a process owned by a (possibly different) scheduler.
///
/// A one-scheduler VM keeps every local delivery on the direct process-table
/// path. With sibling schedulers, the residency resolver sends this envelope
/// to the current owner and wakes that scheduler's inbox drain.
///
/// The variant set mirrors the signal surface the design enumerates as crossing
/// schedulers ("link/unlink, monitor DOWN, exit, group-leader, port-data, timer
/// fire targeting a remote-scheduler pid", `multi-scheduler-runtime.md` H4). It
/// is the same logical surface `dreamvm_process::Signal` carries within one
/// scheduler; `CrossSchedSignal` is the transport envelope that carries it to
/// the owning scheduler, where it is applied into the local
/// `Process.signal_queue` / mailbox under that scheduler's `&mut`.
///
/// # Layer note
///
/// Payloads use layer-4 identities plus [`OffHeapTerm`] and never the layer-6
/// `ExitReason` / `Signal` types: `CrossSchedSignal` must stay `Send` and cheap
/// to move across the inbox, exactly as [`crate::dist_inbox::DistEvent`] carries
/// a detached exit reason and converts it at the drain site. The R2 drain
/// materializes the term and converts it to `ExitReason` before writing to the
/// table.
#[derive(Debug, Clone)]
pub enum CrossSchedSignal {
    /// A message sent to `target`'s mailbox (`Pid ! Msg`, `erlang:send/2,3`,
    /// `{Name, Node}` resolved to a local pid on another scheduler).
    Send {
        /// The owning-scheduler-local destination pid.
        target: Pid,
        /// The message term.
        msg: OffHeapTerm,
        /// The three-state seq_trace message token (PRESERVE / RESET / INSTALL),
        /// in the layer-4 transport shape. `dreamvm-process` converts the sender's
        /// `MsgToken` into this at the routing site and back at the drain, so a
        /// tokenless USER send RESETS (and an active one INSTALLS) across the
        /// scheduler seam exactly as the resident `N = 1` path does.
        token: StagedToken,
        /// EEP-76 priority flag: `true` when this is an
        /// `erlang:send(PrioAlias, Msg, [priority])` that resolved to a target
        /// owned by a sibling scheduler. The owning scheduler honours it by
        /// folding the staged message into the mailbox's priority prefix
        /// (`Inbox::push_priority_message`) rather than the tail, so a priority
        /// send that crosses the scheduler seam stays priority-first instead of
        /// collapsing to an ordinary message. `false` for every ordinary send
        /// (the overwhelming common case; byte-identical to the pre-EEP-76
        /// envelope).
        priority: bool,
    },
    /// A link request from `from` to `target` (`erlang:link/1`). The target
    /// scheduler records the reverse link under its `&mut`.
    Link {
        /// The process being linked to (owned by the destination scheduler).
        target: Pid,
        /// The linking process (the sender's pid).
        from: Pid,
    },
    /// An unlink request (`erlang:unlink/1`).
    Unlink {
        /// The process being unlinked from.
        target: Pid,
        /// The unlinking process.
        from: Pid,
        /// The unlink-operation id minted by the initiator. The target echoes it
        /// in its [`Self::UnlinkAck`] so the initiator can match the ack against
        /// its `links_unlinking` entry and clear its own link half. Carried (not
        /// zeroed) so a cross-scheduler unlink completes the async protocol.
        id: u64,
    },
    /// An unlink acknowledgement (the OTP async-unlink-id protocol): the target
    /// that drained a [`Self::Unlink`] replies to the unlink *initiator* on its
    /// home scheduler so the initiator can remove its own link half. The `id`
    /// correlates to the initiator's `links_unlinking` entry (a stale id is
    /// silently discarded). Needed at N>1 so a cross-scheduler unlink completes
    /// (the initiator clears its half) instead of stranding the link.
    UnlinkAck {
        /// The unlink initiator receiving the ack (owns this on its scheduler).
        target: Pid,
        /// The process acking (the original unlink target).
        from: Pid,
        /// The unlink-operation id, matched against `links_unlinking`.
        id: u64,
    },
    /// A monitor establishment (`erlang:monitor/2`): `from` watches `target`
    /// under monitor `mref`. The target scheduler records the watcher.
    Monitor {
        /// The monitored process.
        target: Pid,
        /// The watching process.
        from: Pid,
        /// The monitor reference minted by the watcher.
        mref: Ref,
    },
    /// A monitor teardown (`erlang:demonitor/1`).
    Demonitor {
        /// The monitored process.
        target: Pid,
        /// The monitor reference to drop.
        mref: Ref,
    },
    /// A `'DOWN'` delivery to a watcher whose monitored process exited on
    /// another scheduler. `target` is the watcher; `mref` keys the monitor;
    /// `reason` is the exit reason term.
    MonitorDown {
        /// The watcher receiving the `'DOWN'`.
        target: Pid,
        /// The monitor reference.
        mref: Ref,
        /// The monitored process that went down.
        watched: Pid,
        /// The exit reason term (converted to `ExitReason` at the drain site).
        reason: OffHeapTerm,
    },
    /// An exit signal (`erlang:exit/2`, link propagation across schedulers).
    /// `target` is the recipient; `from` is the signalling process; `reason` is
    /// the exit reason term.
    Exit {
        /// The process receiving the exit signal.
        target: Pid,
        /// The process sending the exit signal.
        from: Pid,
        /// The exit reason term.
        reason: OffHeapTerm,
        /// Whether this exit is a *link-propagated* exit (a linked peer died)
        /// rather than a direct `erlang:exit/2`. The receiver's signal drain
        /// reads this to apply OTP's link-exit trap semantics: a `normal`
        /// link-exit is inert against a non-trapping partner, and the EXIT
        /// message tagging differs from a direct `exit/2`. `false` for `exit/2`,
        /// `true` for the `exit_process` link cascade.
        link_exit: bool,
        /// EEP-76 priority delivery. `true` only for a `[priority]` exit routed
        /// through an active *priority alias* (`exit(PrioAlias, R, [priority])`),
        /// so the resulting `{'EXIT', ...}` message is folded into the receiver's
        /// priority prefix ahead of ordinary mailbox traffic when the receiver
        /// traps exits. `false` for every plain-pid `exit/2` and every link
        /// cascade (a link-exit's priority is re-derived at the receiver from its
        /// own `priority_links`, not carried on the envelope). OTP gates the
        /// receiver read on `X_PRIO & ERTS_ML_FLG_PRIO_ALIAS`
        /// (`erl_proc_sig_queue.c:4670`); the sender resolves the alias's
        /// priority-ness locally, so the bit is authoritative here.
        priority: bool,
    },
    /// A group-leader change (`erlang:group_leader/2`) targeting a process on
    /// another scheduler.
    GroupLeader {
        /// The process whose group leader is being set.
        target: Pid,
        /// The new group-leader pid.
        group_leader: Pid,
    },
    /// A validated process system task delivered to a sibling-owned target.
    /// The owning scheduler stages it into the target's process-signal stream;
    /// the target replies only after executing the task.
    SystemTask {
        /// Process that must execute the task.
        target: Pid,
        /// Process that receives the tagged result tuple.
        requester: Pid,
        /// Opaque request correlation value.
        request_id: OffHeapTerm,
        /// Validated operation payload.
        task: CrossSchedSystemTask,
    },
    /// A wakeup hint for `target` (ADR 0022 decoupled delivery): "new entries may
    /// have been staged into `target`'s `Inbox` -- ingest and schedule it."
    ///
    /// This is the wakeup half of the delivery/placement split. A cross-scheduler
    /// sender delivers by staging DIRECTLY into the receiver's migration-stable
    /// `Arc<InboxProducer>` (ordered, FIFO-safe) and then emits this `Wake` onto
    /// the receiver's CURRENT owning-scheduler inbox so that scheduler ingests the
    /// producer + marks `target` runnable. UNLIKE the delivery signals this
    /// replaced, a `Wake` carries NO payload and NO ordering obligation -- it is
    /// idempotent ("ingest whatever is staged"), so a `Wake` that races migration,
    /// arrives stale, or is dropped can never reorder messages; it only affects
    /// wake latency (recovered by the next reduction-boundary ingest and by
    /// `install_migrated` ingesting on arrival). It is therefore forwardable one
    /// hop like any process-targeted signal, but as a coordination hint (the
    /// per-scheduler inbox), never re-staged into a producer.
    Wake {
        /// The process to ingest + schedule.
        target: Pid,
    },
    /// An introspection request (`erlang:process_info(OtherPid, Key)` for a
    /// snapshot key) routed to the target's owning scheduler (observability
    /// O4a, ADR 0016 / `docs/design/observability-o4-introspection.md`).
    ///
    /// Unlike every other variant -- all fire-and-forget -- this is the first
    /// *request/reply* signal. The target's owning scheduler does NOT answer it
    /// at the drain (the live `call_stack`/`pdict`/`ip` live in the layer-7
    /// `ProcessImpl`, materialised only when the interpreter runs the target's
    /// slot). Instead the drain PARKS it onto the target `Process`'s
    /// `pending_introspect` field; the interpreter drains that at the target's
    /// next slot, snapshots its own state via `process_info_self_exec_state`
    /// (the SAME builder the self-case uses -- one builder, two entry points,
    /// OTP's invariant), and delivers the result back.
    ///
    /// This variant carries only the layer-4 `Pid`/`Ref` identity + a compact
    /// item set, so it stays `Send` + `Clone` and cheap on the inbox (the
    /// layer-note discipline). The reply transport is NOT in this enum: at N=1
    /// the interpreter elides the inbox hop and parks directly onto the local
    /// target with an [`IntrospectReply`] cell the trapped requester polls; the
    /// N>1 reply-routing (a mailbox `{req_ref, Result}` via `table.send`) is the
    /// R6 pickup (the drain arm + this variant lie dormant at N=1, exactly as
    /// the other variants do today).
    IntrospectRequest {
        /// The process to introspect (owning-scheduler-local).
        target: Pid,
        /// The process that gets the reply (the trapped requester).
        requester: Pid,
        /// Correlates the reply to the requester's trapped `process_info` BIF.
        req_ref: Ref,
        /// Which snapshot keys to compute.
        items: IntrospectItems,
    },
    /// An introspection *reply* (the N>1 request/reply RESUME leg, K-A 5f):
    /// the result the target's owning scheduler computed for an
    /// [`Self::IntrospectRequest`] (or [`Self::CheckProcessCode`]) routed back to
    /// the *requester*'s home scheduler so the trapped requester resumes.
    ///
    /// At N=1 this variant is never enqueued: the requester and target share one
    /// scheduler thread, so the serve point fills the request's local
    /// [`IntrospectReply`] poll-cell directly (the inbox hop is elided, exactly as
    /// [`Self::IntrospectRequest`] is). At N>1 the requester traps on a per-`req_ref`
    /// reply SLOT (the mechanism `io_reply` uses: a `HashMap<Ref, Arc<Mutex<..>>>`
    /// on the requester `Process`); the owner serve point routes this variant to
    /// the requester's home, whose drain fills that slot and the requester's trap
    /// future resolves on its next poll.
    ///
    /// `target` is the REQUESTER (so the router picks the requester's home, not the
    /// introspected process's). `req_ref` correlates to the trapped requester's
    /// reply slot; `result` is the already-built layer-4 reply term (a snapshot
    /// proplist/tuple or a `check_process_code` boolean), detached off-heap by the
    /// serve point before it leaves the target's arena -- so it stays `Send` +
    /// `Clone` on the inbox like every other payload.
    IntrospectReply {
        /// The trapped requester receiving the reply (owning-scheduler-local on
        /// its own home -- the router resolves THIS pid's home, not the target's).
        target: Pid,
        /// Correlates the reply to the requester's trapped `process_info` /
        /// `check_process_code` BIF (its `introspect_reply_waiters` slot key).
        req_ref: Ref,
        /// The computed reply term (a `process_info` snapshot proplist/tuple or a
        /// `check_process_code` boolean), built by the owner serve point.
        result: OffHeapTerm,
    },
    /// A `check_process_code` live-frame request (`soft_purge` / `purge`,
    /// observability O4d, ADR 0016 / `docs/design/observability-o4-introspection.md`).
    ///
    /// The same self-serve-at-next-slot shape as [`Self::IntrospectRequest`],
    /// but the target's per-process op is a BOOLEAN frame scan, not a key-term
    /// build: "does this process have a live frame (continuation pointer / return
    /// address) into the OLD instance of `module`?" The DREAM analogue of OTP's
    /// `ERTS_PSTT_CPC` system task (`erl_process.c`, `beam_bif_load.c`
    /// `check_process_code`). The purge orchestrator fans these out across every
    /// process and collects: `soft_purge` refuses iff any process answers `true`.
    ///
    /// `module` is the layer-4 module-name atom (a `Term`); the OLD-instance
    /// identity itself (the `Arc<DreamModule>` generation) lives at the interp
    /// layer and is resolved at the serve point from the code server, so it
    /// cannot ride this layer-5 envelope -- only the name does. The reply rides
    /// the same [`IntrospectReply`] cell (a boolean `Term`).
    ///
    /// Dormant at N=1 (the purge orchestrator elides the inbox hop and parks the
    /// request directly onto each local target); the cross-scheduler fan-out is
    /// the R6 pickup, co-designed with the N>1 quiesce barrier (the one
    /// genuinely-new N>1 primitive O4d needs -- see the O4 design doc section 6).
    CheckProcessCode {
        /// The process to scan (owning-scheduler-local).
        target: Pid,
        /// The purge orchestrator that gets the boolean verdict.
        requester: Pid,
        /// Correlates the reply to the trapped purge BIF.
        req_ref: Ref,
        /// The module whose OLD instance the scan looks for (name atom).
        module: OffHeapTerm,
    },

    /// A `suspend_process` request routed to the owning scheduler of a
    /// SIBLING-owned target (`erlang:suspend_process/1,2` /
    /// `erts_internal:suspend_process/2` at N>1).
    ///
    /// The per-suspender suspend COUNT lives on the target's `Process` record
    /// (`Process::suspenders`), which is only mutable under the target's owning
    /// scheduler's `&mut`. A suspender on a different scheduler therefore cannot
    /// apply the suspend itself; it routes this request to the owner, whose drain
    /// applies `ProcessTable::suspend_target` (incrementing the count, flipping
    /// the target to `Suspended`) and acks the boolean result back via the shared
    /// [`Self::IntrospectReply`] reply leg (K-A 5f) so the trapped synchronous
    /// caller resumes. The `unless_suspending` opt is resolved at the owner
    /// because the count it consults is owner-side state.
    ///
    /// Reuses the introspection request/reply machinery -- the requester traps on
    /// a `introspect_reply_waiters[req_ref]` slot, the owner routes an
    /// `IntrospectReply { target: requester, req_ref, result }` home -- rather than
    /// building a second request/reply primitive. Never enqueued at N=1 / for a
    /// self-owned target (the BIF applies the suspend against its own table
    /// directly there).
    SuspendProcess {
        /// The process to suspend (owning-scheduler-local).
        target: Pid,
        /// The suspender that gets the ack (the trapped caller).
        requester: Pid,
        /// Correlates the ack to the requester's trapped suspend BIF.
        req_ref: Ref,
        /// `suspend_process/2`'s `unless_suspending` opt: when set, the owner
        /// acks `false` (no increment) if `requester` is already suspending the
        /// target, matching OTP's caller-monitor `unless_suspending` check.
        unless_suspending: bool,
    },

    /// A `resume_process` request routed to the owning scheduler of a
    /// SIBLING-owned target (`erlang:resume_process/1` at N>1). The mirror of
    /// [`Self::SuspendProcess`]: the owner applies `ProcessTable::resume_target`
    /// (decrementing this suspender's count, re-enqueuing the target when the
    /// total hits zero) and acks the result -- `true`, or `badarg` when the
    /// requester holds no suspend on the target (OTP's "no previous suspend or
    /// dead suspendee") -- back via the shared [`Self::IntrospectReply`] reply
    /// leg. Never enqueued at N=1 / for a self-owned target.
    ResumeProcess {
        /// The process to resume (owning-scheduler-local).
        target: Pid,
        /// The resumer that gets the ack (the trapped caller).
        requester: Pid,
        /// Correlates the ack to the requester's trapped resume BIF.
        req_ref: Ref,
    },

    /// An on-exit release of a suspend a now-DEAD suspender held on a
    /// SIBLING-owned target (#138), routed to the target's owning scheduler.
    ///
    /// The mirror of [`Self::SuspendProcess`] for the exit-cleanup path. When a
    /// process exits, its owning scheduler releases the suspends it held. The
    /// per-suspender count lives on each target's `Process` record, mutable only
    /// under the target's owning `&mut`; for a co-resident target the exit path
    /// releases it inline (`ProcessTable::release_suspends_by`), but for a
    /// SIBLING-owned target it cannot -- so it routes this signal to the owner,
    /// whose drain applies `ProcessTable::release_suspend_of` (dropping the dead
    /// suspender's WHOLE nested count on the target and resuming the target if its
    /// total thereby reaches zero).
    ///
    /// UNLIKE [`Self::SuspendProcess`] / [`Self::ResumeProcess`] this is
    /// FIRE-AND-FORGET: the suspender is already dead, so there is no trapped
    /// caller to ack and no reply leg. It is idempotent -- an entry the target no
    /// longer carries (the suspender resumed it before dying, or it never took
    /// effect) is a harmless no-op at the owner -- matching OTP's suspend-monitor
    /// DOWN auto-resume, whose target may live on any scheduler. Never enqueued at
    /// N=1 / for a co-resident target (the exit path releases those inline).
    ReleaseSuspend {
        /// The process to release from suspension (owning-scheduler-local).
        target: Pid,
        /// The now-dead suspender whose suspend on `target` is being released.
        suspender: Pid,
    },

    /// A cross-scheduler `erlang:cancel_timer/1,2` / `read_timer/1,2` routed to
    /// the scheduler that ARMED the timer (#126).
    ///
    /// A timer lives in the wheel of the scheduler it was armed on; that wheel is
    /// single-owner (`&mut ProcessTable`), so a caller on a different scheduler
    /// (its process migrated after arming) cannot consult it. The timer ref
    /// carries the arming scheduler's home (its third id word -- see
    /// `dreamvm_timer::arming_home_of_ref`), so the BIF routes THIS request to
    /// that home. The owner consults ITS wheel under its `&mut` (the SAME
    /// `TimerWheel::cancel` / `read` the local path uses) and replies:
    ///
    /// - `cancel = true`: remove the timer, reply the remaining ms (or `false`).
    /// - `cancel = false`: peek the remaining ms (or `false`) without removing.
    ///
    /// The reply leg mirrors [`Self::SuspendProcess`]: a SYNC request
    /// (`async_mode = false`) traps the caller on its `introspect_reply_waiters`
    /// slot, and the owner routes a [`Self::IntrospectReply`] back carrying the
    /// result term (`ok` when `info = false`, else the remaining ms / `false`).
    /// An ASYNC request (`async_mode = true`) has already returned `ok` on the
    /// caller's scheduler; the owner instead delivers the `{cancel_timer | \
    /// read_timer, Ref, Result}` info message to `requester` (unless
    /// `info = false`), matching OTP `access_sched_local_btm`'s remote arm.
    ///
    /// This is a COORDINATION signal routed by HOME index (via
    /// `ProcessTable::route_migration_to`), not by target pid: the arming
    /// scheduler owns the wheel regardless of where `requester` currently lives.
    /// It is never enqueued at N=1 / for a self-armed timer (the BIF consults its
    /// own wheel directly there).
    AccessTimer {
        /// The `0`-based home index of the scheduler that armed the timer -- the
        /// routing key (where the wheel lives).
        arming_home: usize,
        /// The timer ref in the wheel's key shape (creation-0 normalized).
        timer_ref: Ref,
        /// The caller that gets the ack / async info message.
        requester: Pid,
        /// Correlates the ack to the caller's trapped BIF (sync path only).
        req_ref: Ref,
        /// `true` = `cancel_timer` (remove); `false` = `read_timer` (peek).
        cancel: bool,
        /// `true` = async (owner delivers the info message); `false` = sync (owner
        /// routes an `IntrospectReply` to the trapped caller).
        async_mode: bool,
        /// The `{info, Bool}` opt: when `false`, the sync reply is `ok` and the
        /// async path delivers no info message.
        info: bool,
    },

    /// A migration *request* (multi-scheduler M1): the thief (idle scheduler)
    /// asks the victim (owning scheduler) to hand off the named process. The
    /// `requester_home` is the thief's `0`-based home index, so the victim knows
    /// which sibling inbox to send the [`Self::Migrate`] handoff to.
    ///
    /// This is the first *request* arm that produces a *new outbound signal* on
    /// the destination's thread (the victim, on its drain, packs the records and
    /// routes a `Migrate` back to the thief). The `IntrospectRequest` arm parks
    /// and self-serves at the target's next slot; this arm acts immediately at
    /// the victim's drain, under the victim's `&mut`, because removing the
    /// records IS the lawful single-owner mutation.
    ///
    /// The victim grants the request only for a pid that is still local,
    /// runnable, and not pinned (`Process::is_migratable` + a live `Task`); an
    /// ineligible request is silently dropped (the thief re-probes -- M2). The
    /// See "Migration handoff" in `docs/design/scheduler-migration.md` for the
    /// complete request and installation protocol.
    ///
    /// # N=1 dormant
    ///
    /// At N=1 no outbox is installed, no steal trigger exists (M2), and the
    /// handoff variant is never enqueued -- the suite stays byte-identical.
    MigrateRequest {
        /// The process the thief wants to acquire (victim-scheduler-local).
        pid: Pid,
        /// The thief's `0`-based home index -- where the victim routes the
        /// resulting [`Self::Migrate`] handoff.
        requester_home: usize,
    },

    /// A migration handoff: the victim hands the packed process and task
    /// records to the thief. The thief installs them into
    /// its own tables under its `&mut` at its next drain and enqueues the pid on
    /// its run queue.
    ///
    /// The payload is an opaque `Box<dyn MigrationPayload>` because the records
    /// it carries (`Process` is layer 6, `Task` is layer 7) cannot be named by
    /// `dreamvm-resources` (layer 5). The transport moves the trait object
    /// without inspecting it -- the same discipline by which the inbox carries
    /// detached term payloads it does not interpret; the drain in `dreamvm-sched`
    /// downcasts back to the concrete `MigratableProcess`. This reuses the one
    /// inbox notify/drain seam (the design's decided default; a dedicated typed
    /// migration channel is the measured-cost alternative, deferred).
    ///
    /// Wrapped in [`MigratePayload`] so the enum's `#[derive(Clone, Debug)]` keeps
    /// working (the wrapper forwards `Clone` to `clone_box` and `Debug` to the
    /// trait); migration signals are never actually cloned in production (one
    /// handoff, moved once).
    Migrate(MigratePayload),
}

/// Which execution-state snapshot keys an [`CrossSchedSignal::IntrospectRequest`]
/// asks the target to compute -- the DREAM analogue of OTP's `item_ix[]` array
/// (`erl_proc_sig_queue.c` process-info request).
///
/// O4a ships exactly one key (`current_stacktrace`) to prove the request /
/// serve / reply round-trip end-to-end. O4b adds the stack + dictionary keys
/// (`dictionary`, `{dictionary, Key}`, `stack_size`, `catchlevel`, `label`,
/// `backtrace`); O4c extends further (`current_function`,
/// `garbage_collection_info`, ...). The variant is `#[non_exhaustive]`-free
/// per ADR 0007 (pre-1.0, no API hardening) and grows additively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntrospectItems {
    /// `process_info(Pid, current_stacktrace)` -- the O4a proof key.
    CurrentStacktrace,
    /// `process_info(Pid, dictionary)` -- the full process dictionary as a
    /// `[{K, V}]` list (O4b). OTP `ERTS_PI_IX_DICTIONARY`.
    Dictionary,
    /// `process_info(Pid, {dictionary, Key})` -- a single dictionary entry,
    /// `undefined` when absent (O4b). The looked-up key rides in the request
    /// (OTP `ERTS_PI_IX_DICTIONARY_LOOKUP`, the `ERTS_PI_FLAG_KEY_TUPLE2`
    /// arm). It is a plain `Term` carried by the layer-4 envelope, exactly as
    /// [`CrossSchedSignal::Send`]'s `msg` is -- it stays `Send` + `Clone`.
    DictionaryKey(OffHeapTerm),
    /// `process_info(Pid, stack_size)` -- the target's stack size in words
    /// (O4b). OTP `ERTS_PI_IX_STACK_SIZE` (`STACK_START - stop`); DREAM serves
    /// it via the snapshot because the Y-stack lives in the layer-7
    /// `ProcessImpl` (the observable `{stack_size, N}` term is identical).
    StackSize,
    /// `process_info(Pid, catchlevel)` -- the depth of active `catch`/`try`
    /// frames (O4b). OTP `ERTS_PI_IX_CATCHLEVEL` (`make_small(catchlevel(rp))`);
    /// DREAM's catch stack lives in the layer-7 `ProcessImpl`, so it routes via
    /// the snapshot (the `{catchlevel, N}` term is identical).
    CatchLevel,
    /// `process_info(Pid, label)` -- the `'$process_label'` pdict entry, or
    /// `undefined` when unset (O4b). OTP `ERTS_PI_IX_LABEL`.
    Label,
    /// `process_info(Pid, backtrace)` -- the text stack dump as a binary
    /// (O4b). OTP `ERTS_PI_IX_BACKTRACE` (`erts_stack_dump`).
    Backtrace,
    /// `process_info(Pid, current_function)` -- the target's currently-executing
    /// `{M, F, A}` (or `undefined`) (O4c). OTP `ERTS_PI_IX_CURRENT_FUNCTION`
    /// (`current_function`, `erl_bif_info.c:2341`); the MFA is derived from the
    /// target's live `ip` + `call_stack`, which live in the layer-7
    /// `ProcessImpl`, so it routes via the snapshot.
    CurrentFunction,
    /// `process_info(Pid, current_location)` -- the target's current
    /// `{M, F, A, Loc}` with location info (O4c). OTP
    /// `ERTS_PI_IX_CURRENT_LOCATION` (the `full_info` arm of
    /// `current_function`). DREAM has no source locations at v0.6, so `Loc` is
    /// `[]` (the additive structural difference O4a documented for
    /// `current_stacktrace` frames); the observable 4-tuple shape is identical.
    CurrentLocation,
    /// `process_info(Pid, garbage_collection_info)` -- the 11-key GC-counter
    /// proplist in OTP's fixed order (O4c). OTP
    /// `ERTS_PI_IX_GARBAGE_COLLECTION_INFO` (`erts_process_gc_info`,
    /// `erl_gc.c:3627-3695`). One element (`stack_size`) needs the layer-7
    /// Y-stack, so the whole key routes via the snapshot for a consistent
    /// point-in-time view (the values come from `Process::gc_info_snapshot`
    /// plus the interp's `y_top`; allocator-dependent counts are pinned
    /// structurally, not byte-exact -- the O4 design's section-8 rule).
    GcInfo,
    /// `check_process_code` live-frame scan (`soft_purge` / `purge`, O4d). NOT a
    /// `process_info` key-term build: the per-process op is a BOOLEAN -- "does
    /// this process hold a live frame (continuation pointer / return address)
    /// into the OLD instance of the carried module?" -- the DREAM analogue of
    /// OTP's `check_process_code` `is_CP` stack scan (`beam_bif_load.c:1175`).
    /// The carried `Term` is the module-name atom; the serve point resolves the
    /// OLD-instance `Arc<DreamModule>` (the generation identity, layer 6/7) from
    /// the code server and scans this process's `cur_module` / `dispatch_module`
    /// / `call_stack` frame modules by `Arc::ptr_eq`. The reply is a boolean
    /// `Term` (`true` / `false`) on the shared [`IntrospectReply`] cell. Unlike
    /// the `process_info` snapshot keys, this one fans out to EVERY process and
    /// the orchestrator collects (a barrier over N replies), not a single-target
    /// request/reply (O4 design section 3).
    CheckProcessCode(OffHeapTerm),
    /// `process_info(Pid, [Key, ...])` -- the LIST-of-keys form (DT-CT-3). The
    /// carried `Vec` holds one [`KeyListItem`] per requested key, IN REQUEST
    /// ORDER. Each item is either a layer-7 [`Snapshot`](KeyListItem::Snapshot)
    /// key (served at the target's serve point against its live `ProcessImpl`)
    /// or an already-`Resolved` layer-6 entry (computed by the REQUESTER at
    /// request time, while the target was still parked -- so layer-6 keys whose
    /// value depends on the target's scheduling state, e.g. `status`, observe
    /// the parked state, NOT the transient `running` the serve slot would show;
    /// OTP `erl_bif_info.c:1665-1685` makes the same correction for a
    /// request-for-other).
    ///
    /// The serve point fills the `Snapshot` slots and emits the `Resolved` slots
    /// verbatim, assembling the OTP-ordered `[{Key, Value}, ...]` list with
    /// `ERTS_PI_FLAG_ALWAYS_WRAP` (every entry wrapped, so `{registered_name,
    /// []}` appears even where the single-key form returns a bare `[]`).
    ///
    /// Routing the WHOLE list through one parked request (rather than N parked
    /// requests) gives a single point-in-time snapshot + a single trap/resume,
    /// matching OTP's single-pass `process_info_bif` over the item array.
    /// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_bif` (the
    /// list arm + the `for (item_ix_ix = item_len - 1; ...)` result builder).
    KeyList(Vec<KeyListItem>),
    /// A single LAYER-6 `process_info` key routed to a SIBLING-owned target's
    /// owning scheduler for resolution (the cross-scheduler request/reply RESUME
    /// leg, K-A 5f). The carried `Term` is the raw key (`status`, `links`,
    /// `message_queue_len`, `memory`, `registered_name`, ...).
    ///
    /// The owning scheduler resolves it via the layer-6 `process_info` BIF
    /// against its table at request-arrival time -- while the target is still
    /// parked, so the answer reflects the parked scheduling state (OTP's
    /// request-for-other correction). The reply is the BARE single-key value
    /// (NOT `{Key, Value}`-wrapped), matching the single-key `process_info/2`
    /// shape. Never appears at N=1 / for a self-owned target (the requester reads
    /// its own table directly there -- the local fast path / generic BIF).
    OwnerLayer6(OffHeapTerm),
}

/// One element of a [`IntrospectItems::KeyList`] (DT-CT-3), in request order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyListItem {
    /// A layer-7 snapshot key: the carried [`IntrospectItems`] is served at the
    /// target's serve point against its live `ProcessImpl`. (Never itself a
    /// `KeyList` -- one level only.)
    Snapshot(IntrospectItems),
    /// A layer-6 key the requester already resolved (while the target was
    /// parked). The carried `Term` is the FINAL `{Key, Value}` entry, emitted
    /// verbatim by the serve point. Used on the LOCAL/self path, where the
    /// requester's table holds the target's record.
    Resolved(OffHeapTerm),
    /// A layer-6 key routed to a SIBLING-owned target's owning scheduler for
    /// resolution (K-A 5f). The carried `Term` is the raw key; the owning
    /// scheduler resolves it (via the layer-6 BIF, ALWAYS_WRAP) against its table
    /// at request-arrival time -- while the target is parked -- and folds it into
    /// the list. The requester cannot pre-resolve it (its table lacks the sibling
    /// target's record), so unlike `Resolved` the value is filled at the owner.
    OwnerResolve(OffHeapTerm),
}
/// (observability O4a).
///
/// At N=1 the requester and target share one scheduler thread. The requester's
/// `process_info` BIF traps on a future that polls this cell; the target's
/// interpreter slot fills it via [`IntrospectReply::deliver`]. The scheduler
/// polls the trap future at each slot boundary (`resume_completed_traps`, the
/// landed trap substrate) with a noop waker, so no real waker wiring is needed
/// -- a filled cell is observed on the next poll.
///
/// # Why a hand-rolled `Arc<Mutex<Option<OffHeapTerm>>>` and not `tokio::sync::oneshot`
///
/// `dreamvm-resources` is layer 5 and stays tokio-free so its loom suite
/// compiles under `--cfg loom` (the same reason `CrossSchedSignal` lives here).
/// A `std::sync::Mutex` cell is loom-model-checkable; a tokio oneshot is not.
/// The cell is the reply analogue of the [`Channel`] request transport.
///
/// # N>1 (R6) note
///
/// At N>1 a cross-scheduler requester cannot share an `Arc` poll-cell with a
/// target on another thread and have the trap resume cheaply (the requester's
/// scheduler must observe the fill). The N>1 reply route is a mailbox
/// `{req_ref, Result}` message via `table.send` (the existing cross-sched Send
/// path) plus a `req_ref` -> trapped-requester resume registry. That wiring is
/// the documented R6 pickup; O4a's cell is the N=1-correct transport and the
/// loom round-trip proof.
#[derive(Clone)]
pub struct IntrospectReply {
    cell: Arc<Mutex<Option<OffHeapTerm>>>,
}

impl IntrospectReply {
    /// Create an empty reply cell. The requester holds one clone (its trap
    /// future polls it); the parked request on the target holds the other (the
    /// serve point fills it).
    pub fn new() -> Self {
        IntrospectReply {
            cell: Arc::new(Mutex::new(None)),
        }
    }

    /// Fill the cell with the computed result. Called by the target's
    /// interpreter slot once it has snapshotted its own execution state. A
    /// second `deliver` overwrites (never happens: one request, one serve).
    pub fn deliver(&self, result: Term) {
        *self.cell.lock().expect("introspect reply cell poisoned") =
            Some(OffHeapTerm::detach(&result));
    }

    /// Take the result if it has been delivered, leaving the cell empty.
    /// Returns `None` while the request is still in flight; the trap future
    /// returns `Poll::Pending` and is re-polled next slot.
    pub fn take(&self) -> Option<Term> {
        self.cell
            .lock()
            .expect("introspect reply cell poisoned")
            .take()
            .map(OffHeapTerm::into_term)
    }

    /// `true` once the serve point has filled the cell, WITHOUT consuming it.
    ///
    /// The O4d purge fan-out (observability O4d) polls many cells to decide
    /// when every candidate has replied; the trapped orchestrator then `take`s
    /// each verdict exactly once on resume. A non-consuming peek is needed so
    /// the readiness check and the verdict read are separate steps.
    pub fn is_delivered(&self) -> bool {
        self.cell
            .lock()
            .expect("introspect reply cell poisoned")
            .is_some()
    }
}

impl Default for IntrospectReply {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for IntrospectReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self.cell.lock().map(|g| g.is_none()).unwrap_or(true);
        f.debug_struct("IntrospectReply")
            .field("pending", &pending)
            .finish()
    }
}

impl CrossSchedSignal {
    /// The owning-scheduler-local pid this signal is destined for.
    ///
    /// The router uses this to pick the destination scheduler's inbox via the
    /// routing function. For [`Self::MigrateRequest`] the "target" is the victim
    /// that owns the requested pid (the pid itself), so the request routes to the
    /// pid's *current* home; for [`Self::Migrate`] it is the pid being handed off
    /// (whose home is the thief once the override is published).
    pub fn target(&self) -> &Pid {
        match self {
            CrossSchedSignal::Send { target, .. }
            | CrossSchedSignal::Link { target, .. }
            | CrossSchedSignal::Unlink { target, .. }
            | CrossSchedSignal::UnlinkAck { target, .. }
            | CrossSchedSignal::Monitor { target, .. }
            | CrossSchedSignal::Demonitor { target, .. }
            | CrossSchedSignal::MonitorDown { target, .. }
            | CrossSchedSignal::Exit { target, .. }
            | CrossSchedSignal::GroupLeader { target, .. }
            | CrossSchedSignal::SystemTask { target, .. }
            | CrossSchedSignal::Wake { target, .. }
            | CrossSchedSignal::IntrospectRequest { target, .. }
            | CrossSchedSignal::IntrospectReply { target, .. }
            | CrossSchedSignal::CheckProcessCode { target, .. }
            | CrossSchedSignal::SuspendProcess { target, .. }
            | CrossSchedSignal::ResumeProcess { target, .. }
            | CrossSchedSignal::ReleaseSuspend { target, .. } => target,
            // `AccessTimer` routes by `arming_home` (via `route_migration_to`),
            // not by a target pid; `requester` is the reply destination. This arm
            // exists only so the router can name a pid uniformly -- it is never
            // consulted for `AccessTimer`'s outbound (home-index) routing.
            CrossSchedSignal::AccessTimer { requester, .. } => requester,
            CrossSchedSignal::MigrateRequest { pid, .. } => pid,
            CrossSchedSignal::Migrate(payload) => payload.0.target_pid(),
        }
    }
}

/// Layer-neutral payload for a cross-scheduler process system task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossSchedSystemTask {
    /// Explicit process collection; `major` forces a full sweep.
    GarbageCollect {
        /// `true` forces a full sweep; `false` requests a minor collection.
        major: bool,
    },
    /// Scan the target for direct references to a module's old generation.
    CheckProcessCode {
        /// Module whose old generation the target is scanned against.
        module: dreamvm_term::AtomIndex,
    },
}

// ---------------------------------------------------------------------------
// MigrationPayload -- the opaque cross-layer cargo the Migrate variant carries.
// ---------------------------------------------------------------------------

/// The opaque record cargo a [`CrossSchedSignal::Migrate`] handoff carries
/// (multi-scheduler M1).
///
/// A migration moves a process's two owned records -- the `Process` (lifecycle:
/// heap, mailbox, links, monitors, signal queue, flags, status; layer 6) and the
/// `Task` (execution: registers, call stack, IP, fcalls; layer 7) -- from the
/// victim scheduler's tables to the thief's. Those types live *above*
/// `dreamvm-resources` (layer 5), which carries the transport, so the layer-5
/// envelope cannot name them. This marker trait is the seam: the concrete
/// `MigratableProcess` (in `dreamvm-sched`, which owns both records) implements
/// it; the transport moves a `Box<dyn MigrationPayload>` it never inspects; the
/// drain in `dreamvm-sched` downcasts back via [`std::any::Any`].
///
/// The trait exposes only what the layer-5 transport legitimately needs: the
/// target pid (for routing / the override directory) and the `Any` downcast +
/// `Debug`/`clone_box` plumbing so the enum's derives keep compiling. It deals
/// in `Pid` (layer 4) only -- the records stay opaque.
pub trait MigrationPayload: std::any::Any + std::fmt::Debug + Send {
    /// The pid of the process being migrated (its routing key + override entry).
    fn target_pid(&self) -> &Pid;

    /// Upcast to [`std::any::Any`] so the owning-layer drain can downcast back to
    /// the concrete payload type it packed.
    fn as_any(self: Box<Self>) -> Box<dyn std::any::Any>;

    /// Clone the boxed payload. Migration signals are never cloned in production
    /// (one handoff, moved once); this exists solely so [`MigratePayload`] can
    /// forward `Clone`, keeping `CrossSchedSignal`'s `#[derive(Clone)]` valid.
    fn clone_box(&self) -> Box<dyn MigrationPayload + Send>;
}

/// A `Clone`/`Debug`-able newtype wrapper around the boxed migration payload, so
/// [`CrossSchedSignal`]'s `#[derive(Clone, Debug)]` keeps compiling with an
/// opaque trait-object field. `Clone` forwards to [`MigrationPayload::clone_box`]
/// and `Debug` to the trait's `Debug` bound.
pub struct MigratePayload(pub Box<dyn MigrationPayload + Send>);

impl MigratePayload {
    /// Wrap a concrete migration payload for transport on the inbox.
    pub fn new(payload: Box<dyn MigrationPayload + Send>) -> Self {
        MigratePayload(payload)
    }

    /// Consume the wrapper and return the inner boxed payload for downcasting at
    /// the owning-layer drain.
    pub fn into_inner(self) -> Box<dyn MigrationPayload + Send> {
        self.0
    }
}

impl Clone for MigratePayload {
    fn clone(&self) -> Self {
        MigratePayload(self.0.clone_box())
    }
}

impl std::fmt::Debug for MigratePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

// ---------------------------------------------------------------------------
// MigrationOverride -- the post-migration pid -> home directory (M1).
// ---------------------------------------------------------------------------

/// Number of shards in the [`MigrationOverride`] map. A small power of two keeps
/// the index (`pid.id() % SHARDS`) a cheap mask and bounds lock contention; at
/// v0.6 migration frequency contention is effectively nil, so this is generous.
const OVERRIDE_SHARDS: usize = 16;

/// The post-migration `pid -> home-scheduler-index` override directory
/// (multi-scheduler M1, the "sharded override" ADR 0014 reserved).
///
/// R6's home resolver is the pure function `pid.id() % N`. Migration breaks its
/// premise: a migrated process no longer lives where `pid.id() % N` says, so the
/// resolver must consult this directory *after* the pure function:
///
/// ```text
/// home_of(pid) = override.get(pid).unwrap_or_else(|| pid.id() % N)
/// ```
///
/// # The N=1 byte-identical guarantee
///
/// The directory is **empty until the first migration**. The fast path is an
/// `is_empty()`-guarded read: with no entries, [`Self::get`] returns `None`
/// without touching a shard lock, so the resolver collapses back to the pure
/// `pid.id() % N` function. At N=1 nothing ever migrates, so no entry is ever
/// written, the `is_empty()` guard is always `true`, and the resolver is
/// byte-identical to R6's. (The guard reads one `AtomicUsize`; the per-shard
/// `RwLock`s are touched only once a migration has actually registered an entry.)
///
/// # Structure
///
/// `OVERRIDE_SHARDS` independent `RwLock<HashMap<ErlPid, usize>>` shards, indexed
/// by `pid.id() % SHARDS`. The sharded-`RwLock` choice (over `dashmap`) avoids a
/// new dependency, mirroring [`Channel`]'s hand-rolled `Arc<Mutex<Vec>>` -- and
/// at v0.6 migration frequency a `dashmap` would buy nothing measurable (the
/// design's open-question default). The map is `Arc`-shared across all schedulers
/// via `Environment`, the one place the N schedulers coordinate.
///
/// # Entry lifecycle
///
/// Written at migration (`V` publishes `pid -> thief_home` when it packs the
/// process), overwritten on a subsequent migration, and *scrubbed at process
/// exit* (the owning scheduler removes the entry in the same exit path that
/// removes the `Process` from its table). The map's size is bounded by the count
/// of currently-migrated-live processes, not total migrations.
pub struct MigrationOverride {
    /// Per-shard `pid -> home-index` maps. Empty until the first migration.
    /// Keyed on the canonical `erly_symbols::Pid` (`ErlPid`), the same key the
    /// per-scheduler `ProcessTable` and the home resolver use, so the override
    /// consultation is a direct `&ErlPid` lookup with no wrapper allocation.
    shards: Vec<RwLock<std::collections::HashMap<erly_symbols::Pid, usize>>>,
    /// Total live entries across all shards. The `is_empty()` fast-path guard:
    /// `home_of` reads this one atomic and skips the shard lock entirely when it
    /// is zero -- so the no-migration case (every N=1 run, every un-migrated pid)
    /// pays one relaxed atomic load, never a lock.
    len: AtomicUsize,
}

impl MigrationOverride {
    /// Create an empty override directory (no entries; the pure-resolver fast
    /// path is active).
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(OVERRIDE_SHARDS);
        for _ in 0..OVERRIDE_SHARDS {
            shards.push(RwLock::new(std::collections::HashMap::new()));
        }
        MigrationOverride {
            shards,
            len: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_index(pid: &erly_symbols::Pid) -> usize {
        (pid.id() as usize) % OVERRIDE_SHARDS
    }

    /// `true` when no override entry exists -- the pure `pid.id() % N` resolver is
    /// authoritative. One relaxed atomic load; no shard lock. This is the
    /// N=1-byte-identical fast-path guard.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    /// The overridden home index for `pid`, or `None` when the pure resolver
    /// applies. Short-circuits on the `is_empty` guard so the no-migration path
    /// never takes a shard read lock.
    #[inline]
    pub fn get(&self, pid: &erly_symbols::Pid) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        let shard = &self.shards[Self::shard_index(pid)];
        let guard = shard.read().expect("migration override shard poisoned");
        guard.get(pid).copied()
    }

    /// Publish `pid -> home` (the victim writes this when it packs the process,
    /// before releasing its `&mut`, so a racing send routes to the new home).
    /// Overwrites a prior entry (a second migration re-homes the same pid).
    pub fn set(&self, pid: erly_symbols::Pid, home: usize) {
        let shard = &self.shards[Self::shard_index(&pid)];
        let mut guard = shard.write().expect("migration override shard poisoned");
        if guard.insert(pid, home).is_none() {
            // A new entry: bump the live count so the fast-path guard sees it.
            self.len.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Scrub `pid`'s entry at process exit (the owning scheduler calls this in
    /// the same path that removes the `Process` from its table). A no-op for a
    /// never-migrated pid.
    pub fn remove(&self, pid: &erly_symbols::Pid) {
        // Fast path: nothing to scrub if no migration has ever registered an
        // entry. Avoids a write lock on every process exit at N=1.
        if self.is_empty() {
            return;
        }
        let shard = &self.shards[Self::shard_index(pid)];
        let mut guard = shard.write().expect("migration override shard poisoned");
        if guard.remove(pid).is_some() {
            self.len.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Default for MigrationOverride {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MigrationOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationOverride")
            .field("entries", &self.len.load(Ordering::Acquire))
            .field("shards", &self.shards.len())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Channel<T> -- the MPSC transport the per-scheduler inbox (R2) is built on.
// ---------------------------------------------------------------------------

struct ChannelInner<T> {
    queue: Mutex<Vec<T>>,
    queued: AtomicUsize,
}

type Inner<T> = Arc<ChannelInner<T>>;

/// A minimal multi-producer / single-consumer FIFO channel.
///
/// This is the transport the per-scheduler cross-scheduler inbox (R2) is built
/// on. It generalises the proven [`crate::dist_inbox::DistInbox`] pattern: an
/// `Arc<Mutex<Vec<T>>>` plus a pending count, split into a cloneable [`Sender`]
/// (producers push) and a single [`Receiver`] (the owning scheduler drains the
/// whole buffer at a slot boundary). The whole-buffer drain keeps the lock
/// all-but-uncontended (one `Vec::push` per producer, one `mem::take` per
/// consumer), and the pending count lets empty scheduler slots skip the lock.
///
/// Landed in R1 -- ahead of the R2 inbox wiring -- so loom harness #1 can model
/// FIFO + no-loss of [`CrossSchedSignal`] values across concurrent producers
/// now, per the R1 DoD ("loom harness #1 (inbox) lands against a
/// `Channel<CrossSchedSignal>` even though only one scheduler exists").
///
/// Generic over the payload so the inbox can carry `CrossSchedSignal` and the
/// loom harness can also exercise it with a cheap stand-in payload. `Channel` is
/// a zero-state factory (like [`crate::dist_inbox::DistInbox`]): the backing
/// buffer lives in the `(Sender, Receiver)` pair `new` returns.
pub struct Channel<T>(std::marker::PhantomData<T>);

/// The producer half of a [`Channel`]. Cloneable; every scheduler (and tokio
/// I/O task) holds a clone of the owning scheduler's sender.
pub struct Sender<T>(Inner<T>);

/// The consumer half of a [`Channel`]. Held by the owning scheduler, which
/// drains the buffer at each slot boundary.
pub struct Receiver<T>(Inner<T>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Sender(Arc::clone(&self.0))
    }
}

impl<T> Channel<T> {
    /// Create a matched `(sender, receiver)` pair sharing one backing buffer.
    ///
    /// Follows the `std::sync::mpsc::channel` ownership model: producers call
    /// [`Sender::send`]; the single consumer calls [`Receiver::drain`].
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> (Sender<T>, Receiver<T>) {
        let inner: Inner<T> = Arc::new(ChannelInner {
            queue: Mutex::new(Vec::new()),
            queued: AtomicUsize::new(0),
        });
        (Sender(Arc::clone(&inner)), Receiver(inner))
    }
}

impl<T> Sender<T> {
    /// Enqueue one value. Never blocks beyond acquiring the lock for a single
    /// `Vec::push`.
    pub fn send(&self, value: T) {
        let mut guard = self.0.queue.lock().expect("cross-sched inbox poisoned");
        guard.push(value);
        self.0.queued.fetch_add(1, Ordering::Release);
    }
}

impl<T> Receiver<T> {
    /// Drain the whole buffer, returning queued values in FIFO order.
    pub fn drain(&self) -> Vec<T> {
        if self.0.queued.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut guard = self.0.queue.lock().expect("cross-sched inbox poisoned");
        let drained = std::mem::take(&mut *guard);
        self.0.queued.store(0, Ordering::Release);
        drained
    }

    /// `true` if no value is currently queued.
    pub fn is_empty(&self) -> bool {
        self.0.queued.load(Ordering::Acquire) == 0
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn off(term: Term) -> OffHeapTerm {
        OffHeapTerm::detach(&term)
    }

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    #[test]
    fn cross_sched_signal_target_matches_constructed_pid() {
        let p = test_pid(7);
        let sig = CrossSchedSignal::Send {
            target: p.clone(),
            msg: off(Term::atom(
                erly_symbols::Atom::from_utf8(b"hello").expect("valid"),
            )),
            token: StagedToken::Reset,
            priority: false,
        };
        assert_eq!(sig.target(), &p);
    }

    #[test]
    fn channel_preserves_fifo_across_drain() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);
        tx.send(2);
        tx.send(3);
        assert!(!rx.is_empty());
        assert_eq!(rx.drain(), vec![1, 2, 3]);
        assert!(rx.is_empty());
        assert_eq!(rx.drain(), Vec::<u32>::new());
    }

    #[test]
    fn channel_sender_clone_shares_buffer() {
        let (tx, rx) = Channel::<u32>::new();
        let tx2 = tx.clone();
        tx.send(10);
        tx2.send(20);
        assert_eq!(rx.drain(), vec![10, 20]);
    }

    #[test]
    fn introspect_request_target_matches_constructed_pid() {
        let target = test_pid(7);
        let requester = test_pid(8);
        let req_ref = Ref::new(
            erly_symbols::Ref::new(
                erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom"),
                0,
                &[1, 0, 0],
            )
            .expect("valid ref"),
        );
        let sig = CrossSchedSignal::IntrospectRequest {
            target: target.clone(),
            requester,
            req_ref,
            items: IntrospectItems::CurrentStacktrace,
        };
        // The router picks the target's home scheduler -- never the requester's.
        assert_eq!(sig.target(), &target);
    }

    #[test]
    fn introspect_items_dictionary_key_carries_lookup_key() {
        // The `{dictionary, Key}` form (O4b) carries the looked-up key in the
        // request envelope -- a plain `Term`, like `Send`'s `msg`. The variant
        // stays `Clone` + `PartialEq` so the request can be parked and compared.
        let lookup_key = off(Term::atom(
            erly_symbols::Atom::from_utf8(b"colour").expect("valid"),
        ));
        let item = IntrospectItems::DictionaryKey(lookup_key.clone());
        assert_eq!(item.clone(), IntrospectItems::DictionaryKey(lookup_key));
        // A different key is a different item (PartialEq is structural).
        let other = off(Term::atom(
            erly_symbols::Atom::from_utf8(b"count").expect("valid"),
        ));
        assert_ne!(item, IntrospectItems::DictionaryKey(other));
    }

    #[test]
    fn check_process_code_target_matches_constructed_pid() {
        // O4d: the purge orchestrator fans out a CheckProcessCode per process;
        // the router still picks the SCANNED target's home scheduler, never the
        // orchestrator's (same `target()` contract as every other variant).
        let target = test_pid(11);
        let requester = test_pid(12);
        let req_ref = Ref::new(
            erly_symbols::Ref::new(
                erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom"),
                0,
                &[2, 0, 0],
            )
            .expect("valid ref"),
        );
        let module = off(Term::atom(
            erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid"),
        ));
        let sig = CrossSchedSignal::CheckProcessCode {
            target: target.clone(),
            requester,
            req_ref,
            module,
        };
        assert_eq!(sig.target(), &target);
    }

    #[test]
    fn check_process_code_item_carries_module_name() {
        // The boolean op carries only the layer-4 module-name atom; the
        // OLD-instance Arc identity is resolved at the interp serve point.
        let m = off(Term::atom(
            erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid"),
        ));
        let item = IntrospectItems::CheckProcessCode(m.clone());
        assert_eq!(item.clone(), IntrospectItems::CheckProcessCode(m));
        let other = off(Term::atom(
            erly_symbols::Atom::from_utf8(b"other_mod").expect("valid"),
        ));
        assert_ne!(
            IntrospectItems::CheckProcessCode(off(Term::atom(
                erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid"),
            ))),
            IntrospectItems::CheckProcessCode(other)
        );
    }

    #[test]
    fn migration_override_empty_until_first_set() {
        let ov = MigrationOverride::new();
        assert!(ov.is_empty(), "a fresh override directory is empty");
        // The N=1 byte-identical guarantee: every lookup short-circuits to None
        // without taking a shard lock, so the pure pid.id() % N resolver applies.
        assert_eq!(ov.get(test_pid(1).inner()), None);
        assert_eq!(ov.get(test_pid(999).inner()), None);
    }

    #[test]
    fn migration_override_set_get_remove_roundtrip() {
        let ov = MigrationOverride::new();
        let p = test_pid(7);
        // After a migration registers p -> home 2, the resolver consults it.
        ov.set(p.inner().clone(), 2);
        assert!(!ov.is_empty(), "an entry flips the fast-path guard");
        assert_eq!(ov.get(p.inner()), Some(2));
        // A never-migrated pid still falls through to the pure resolver.
        assert_eq!(ov.get(test_pid(8).inner()), None);
        // A second migration overwrites (V->T then T->U): the entry follows.
        ov.set(p.inner().clone(), 3);
        assert_eq!(ov.get(p.inner()), Some(3));
        // Exit scrubs the entry; the directory returns to empty.
        ov.remove(p.inner());
        assert!(
            ov.is_empty(),
            "scrubbing the last entry re-arms the fast path"
        );
        assert_eq!(ov.get(p.inner()), None);
    }

    #[test]
    fn migration_override_remove_unmigrated_pid_is_noop() {
        let ov = MigrationOverride::new();
        // Removing a pid that was never migrated must not underflow the count or
        // flip is_empty (the exit path calls remove for every dying process).
        ov.remove(test_pid(5).inner());
        assert!(ov.is_empty());
        // One real entry, then a spurious remove of a different pid leaves it.
        ov.set(test_pid(5).inner().clone(), 1);
        ov.remove(test_pid(6).inner());
        assert_eq!(ov.get(test_pid(5).inner()), Some(1));
        assert!(!ov.is_empty());
    }

    #[test]
    fn introspect_reply_round_trips_the_result() {
        let reply = IntrospectReply::new();
        // In flight: nothing delivered yet, so the trap future would poll Pending.
        assert!(reply.take().is_none());

        // The serve point fills the cell; the requester (a clone, modelling the
        // cross-thread share) observes it exactly once.
        let serve_side = reply.clone();
        serve_side.deliver(Term::int(42));

        let got = reply.take().expect("delivered result must be observable");
        assert_eq!(got, Term::int(42));
        // Taken once: the cell is now empty again (no double-resume).
        assert!(reply.take().is_none());
    }
}
