//! Multi-scheduler `MultiSchedulerPool` (`N` OS worker threads) and single-seed
//! deterministic `SimCluster` discrete-event stepper built on `PidSlotDirectory`,
//! `SignalEnvelope`, `DetachedTerm`, `SchedulerDoorbell`, and `LocalTimerWheel`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dreamvm_core_actor::io_port_driver::{PortCmdResult, PortControlStart};
use dreamvm_core_actor::kernel::SUSPEND_HOLD_ACTIVE;
use dreamvm_core_actor::port_trace::PortTraceSink;
use dreamvm_core_actor::trace_registry::ShardControl;
use dreamvm_core_actor::{
    ALIAS_PRIORITY_FLAG, ALIAS_REF_FLAG, Actor, ActorStatus, AsyncActorBody, AsyncFutureHome,
    AsyncHandle, AsyncPoll, AsyncTurnCtx, CopyLiteralsPhase, CopyLiteralsReplies,
    CopyLiteralsRequest, CoreMonitorNodesOpts, CoreNodeTypeOpt, DetachedTerm, ExecutionHome,
    FiberCoroutine, FlightKind, FlightRing, Hibernation, HomeTag, LocalTimerWheel, MaxHeapSize,
    MigrationError, MonitorAlias, MonitorEntry, MonitorOptAtoms, MonitorOpts, NewProcess,
    OriginMonitor, OutboundMsg, PROC_FLAG_ASYNC_DIST, PendingSpawn, PidSlotDirectory,
    PortControlWait, ServiceHome, ServiceHomeObj, SignalEnvelope, SignalFoldResult,
    SocketMonitorAttach, SpawnHeap, SpawnMemOpts, SpawnRefusal, SpawnReplyMode, SpawnTarget,
    SuspendSignal, TermTooLarge, ThreadBridge, ThreadCtx, ThreadHomeHandle, ThreadOutboundEffect,
    ThreadTierPool, TimerToken, TurnOutcome, TurnOutcomeView, TypedGenServer, XRegFile,
    alloc_kernel_ref_id, fold_signal_into_actor, gate_bits, parse_monitor_opts, read_local_ref_id,
    send_tagged_reply,
};
use dreamvm_core_bif::dist_entries;
use dreamvm_core_code::beam_loader::{LoadOptions, load_beam_module_with};
use dreamvm_core_code::{
    CLOSURE_FLAG_HAS_MOD_ID, CodeEvent, CodeEventKind, CodeGen, CodeLoadError, CodeModule,
    CodeOpKind, CodeOpOutcome, CodeOpReceiptKey, CodeOpResult, CodeServer, FAULT_MAX_HEAP_KILLED,
    FAULT_UNCAUGHT_EXCEPTION, ImageSource, LoadOrigin, MAX_ARG, NUM_F_REGS, PreparedCode,
    PurgeStep, SettledCodeOpWatch, StagedBinaryLoad, StagedCodeOp, StagedImage,
};
use dreamvm_core_heap::literal_pool::ActiveLiteralArea;
use dreamvm_core_heap::literal_release::CLA_SCAN_WORDS_PER_RED;
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_heap::{OriginAlloc, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADFUN, ATOM_ERROR, ATOM_EXIT, ATOM_FALSE, ATOM_NORMAL, ATOM_OK, ATOM_PORT,
    ATOM_PROCESS, ATOM_THROW, ATOM_TIMEOUT, ATOM_TRUE, ATOM_UNDEF, ATOM_UNDEFINED, AtomTable,
    BrandWord, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, HDR_CLOSURE, HDR_SUBTAG_MASK, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::beam_ops::{
    alloc_cons_gc, alloc_tuple_gc, await_code_op, bool_word, ensure_cold_state, poll_code_op,
    raise_beam_error, raise_bif_error_with_frame, raise_bif_error_with_info, stage_code_op,
    tuple_arity_of, unpack_proper_list,
};
use crate::interp::{
    GcRoots, InterpTurnEnv, exceeds_max_heap_kill, gc_turn_roots, gc_turn_roots_full,
    next_otp_heap_size, run_turn_with_kernel,
};
use crate::polyglot::{
    PolyglotTurnScratch, poll_polyglot_home_turn, try_resume_suspended_continuation,
};
use crate::trace_ops::PortCallProfile;

/// Ordered side-effect emitted during an actor turn (`Send`, `AliasSend`, `Link`, `Unlink`,
/// `Monitor`, `Demonitor`, `Exit`), preserving strict OTP 21+ causal signal order.
pub enum KernelTurnEvent {
    Send {
        target: RawWord,
        payload: DetachedTerm,
    },
    /// A signal a native function sent for the process during the turn
    /// ([`dreamvm_core_bif::turn_signals`]), delivered in its place among the turn's events.
    Deferred(dreamvm_core_bif::turn_signals::DeferredSignal),
    TracedSend {
        target: RawWord,
        payload: DetachedTerm,
        seq_token: dreamvm_core_actor::DetachedSeqTraceToken,
    },
    CausalSend {
        target: RawWord,
        payload: DetachedTerm,
        seq_token: Option<dreamvm_core_actor::DetachedSeqTraceToken>,
        causal_token: Box<dreamvm_core_actor::CausalToken>,
    },
    /// A message the process sent itself, held uncopied on its own heap by
    /// [`dreamvm_core_actor::MailboxQueue::hold_self_send`] until the send is handled.
    HeldSelfSend {
        target: RawWord,
    },
    AliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
        priority: bool,
    },
    TracedAliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
        priority: bool,
        seq_token: dreamvm_core_actor::DetachedSeqTraceToken,
    },
    CausalAliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
        priority: bool,
        seq_token: Option<dreamvm_core_actor::DetachedSeqTraceToken>,
        causal_token: Box<dreamvm_core_actor::CausalToken>,
    },
    /// Intra-turn self-send flight marker preserving causal `Send -> Recv` order in `FlightRing`.
    FlightSend {
        target: RawWord,
        msg_fp32: u32,
    },
    /// Per-message `FlightKind::Recv` fingerprint emitted on `BRemoveMessage` when `FLIGHT_RING` is armed.
    MessageReceived {
        msg_fp32: u32,
    },
    TraceDeliver {
        tracer: RawWord,
        payload: DetachedTerm,
        has_scheduler_id: Option<bool>,
    },
    SetTrace {
        target: RawWord,
        session: Option<i64>,
        how: bool,
        mask: u32,
        explicit_tracer: Option<RawWord>,
        /// The caller waits for the target to apply the change.
        acknowledge: bool,
    },
    Link {
        target: RawWord,
    },
    Unlink {
        target: RawWord,
    },
    Monitor {
        target: RawWord,
        monitor_ref: u64,
        named_target_atom: u32,
    },
    Demonitor {
        target: RawWord,
        monitor_ref: u64,
    },
    Exit {
        target: RawWord,
        reason: DetachedTerm,
        direct_kill: bool,
    },
    AliasExit {
        alias_ref: u64,
        reason: DetachedTerm,
        priority: bool,
    },
    /// A suspend-protocol step or a `process_display/2` request for `target`. When the
    /// target is gone, `dead_reply` is the `{Tag, Atom}` the sender gets back instead.
    TargetRequest {
        target: RawWord,
        signal: SignalEnvelope,
        dead_reply: Option<(DetachedTerm, u32)>,
    },
    PortExit {
        target: RawWord,
        port: RawWord,
        reason: DetachedTerm,
    },
    /// Hands a new process to its scheduler, behind the spawn's trace events: none of its
    /// own can overtake them (`erl_create_process`, erl_process.c, schedules it last).
    StartProcess {
        sched_id: u16,
        spawn: Box<PendingSpawn>,
    },
}

impl KernelTurnEvent {
    /// The process or port the event signals, or `None` for an alias, whose
    /// owner is not known until it is routed.
    pub fn target(&self) -> Option<RawWord> {
        match self {
            Self::Send { target, .. }
            | Self::TracedSend { target, .. }
            | Self::CausalSend { target, .. }
            | Self::HeldSelfSend { target }
            | Self::FlightSend { target, .. }
            | Self::SetTrace { target, .. }
            | Self::Link { target }
            | Self::Unlink { target }
            | Self::Monitor { target, .. }
            | Self::Demonitor { target, .. }
            | Self::Exit { target, .. }
            | Self::TargetRequest { target, .. }
            | Self::PortExit { target, .. } => Some(*target),
            Self::TraceDeliver { tracer, .. } => Some(*tracer),
            Self::StartProcess { spawn, .. } => Some(spawn.pid),
            Self::AliasSend { .. }
            | Self::TracedAliasSend { .. }
            | Self::CausalAliasSend { .. }
            | Self::AliasExit { .. }
            | Self::MessageReceived { .. }
            | Self::Deferred(_) => None,
        }
    }
}

/// The code `beam`'s program counter belongs to. A spawned native call runs from a
/// trampoline of its own, which no code server holds. The process's entry image may be
/// another generation, so it does not stand in for code that is gone.
fn running_code<'a>(
    beam: &'a dreamvm_core_actor::BeamHome,
    code_server: &'a CodeServer,
) -> Option<&'a CodeModule> {
    if beam.active_mod_id == u32::MAX {
        return Some(&beam.module);
    }
    code_server.get_by_id(beam.active_mod_id)
}

/// The `{Module, Function, Arity}` of the function a process is in, if known
/// (OTP's `p->current`).
fn current_mfa(actor: &Actor, code_server: &CodeServer) -> Option<(u32, u32, u32)> {
    // A parked BIF call is in its trap export, as OTP's trapped process is.
    if let Some(parked) = actor
        .exec
        .cold_suspended
        .as_deref()
        .and_then(|c| c.parked_bif.as_ref())
    {
        let (m, f, a) = parked.trap_mfa;
        return Some((m, f, u32::from(a)));
    }
    match &actor.exec.home {
        ExecutionHome::Beam(beam) => {
            let module = running_code(beam, code_server)?;
            module
                .function_containing_pc(actor.hot.pc)
                .map(|f| (module.name_atom, f.fun_atom, u32::from(f.arity)))
        }
        _ => None,
    }
}

/// Whether `actor` has not run yet: it waits at the entry of the function it was
/// spawned in, with no frame and no reduction spent. OTP's process is then in
/// no function (`beam_apply`); one that ran and waits in a `receive` at a
/// function's entry is indistinguishable here while it has spent no reductions.
fn never_ran(actor: &Actor, code_server: &CodeServer) -> bool {
    match &actor.exec.home {
        ExecutionHome::Beam(beam) => {
            actor.hot.total_reds == 0
                && beam.call_frames.is_empty()
                && beam.saved_words.is_empty()
                && running_code(beam, code_server)
                    .is_some_and(|code| code.find_function_by_entry_pc(actor.hot.pc).is_some())
        }
        _ => false,
    }
}

/// What a turn or a signal drain reports to the system monitors afterwards.
#[derive(Default)]
struct MonitorReport {
    gc: Vec<dreamvm_core_actor::system_monitor::GcEvent>,
    crossings: Vec<dreamvm_core_actor::system_monitor::MsgqCrossing>,
    /// A `long_schedule` turn's milliseconds and its in and out functions.
    long_schedule: Option<(u64, [Option<crate::system_trace::Mfa>; 2])>,
}

/// Starts watching a turn or signal drain for the system monitor events of
/// `flags`: its collections, and its process's message queue length.
#[cold]
fn begin_monitored(
    dir: &PidSlotDirectory,
    flags: u32,
    mailbox: &mut dreamvm_core_actor::MailboxQueue,
) {
    use dreamvm_core_actor::trace_registry::{
        MONITOR_LARGE_HEAP, MONITOR_LONG_GC, MONITOR_LONG_MSGQ,
    };
    if flags & (MONITOR_LONG_GC | MONITOR_LARGE_HEAP) != 0 {
        let limits = dir.monitor_flags.limits();
        dreamvm_core_actor::system_monitor::arm_gc(dreamvm_core_actor::system_monitor::GcWatch {
            long_gc: limits.long_gc,
            large_heap: limits.large_heap,
            test_sleep: dir.monitor_flags.test_long_gc_sleep(),
        });
    }
    if flags & MONITOR_LONG_MSGQ != 0 {
        crate::system_trace::watch_message_queue(dir, mailbox);
    }
}

/// Ends what [`begin_monitored`] started, taking the events it recorded.
#[cold]
fn end_monitored(flags: u32, mailbox: &mut dreamvm_core_actor::MailboxQueue) -> MonitorReport {
    use dreamvm_core_actor::trace_registry::{
        MONITOR_LARGE_HEAP, MONITOR_LONG_GC, MONITOR_LONG_MSGQ,
    };
    MonitorReport {
        gc: if flags & (MONITOR_LONG_GC | MONITOR_LARGE_HEAP) != 0 {
            dreamvm_core_actor::system_monitor::disarm_gc()
        } else {
            Vec::new()
        },
        crossings: if flags & MONITOR_LONG_MSGQ != 0 {
            mailbox.take_msgq_crossings()
        } else {
            Vec::new()
        },
        long_schedule: None,
    }
}

/// Sends `pid`'s system monitor events.
#[cold]
fn send_monitor_report(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    pid: RawWord,
    report: MonitorReport,
) {
    if let Some((ms, mfas)) = report.long_schedule {
        crate::system_trace::report_long_schedule(dir, atoms, pid, ms, mfas);
    }
    for event in &report.gc {
        crate::system_trace::report_gc_event(dir, atoms, event);
    }
    crate::system_trace::report_msgq_crossings(dir, atoms, pid, report.crossings);
}

/// The millisecond clock `long_schedule` measures with (`erts_timestamp_millis`).
fn schedule_clock_ms() -> u64 {
    u64::try_from(dreamvm_core_heap::clock::monotonic_elapsed_duration().as_millis())
        .unwrap_or(u64::MAX)
}

/// `trace_sched` (`erl_trace.c`): `{trace, Pid, What, Where}` for each session
/// tracing the process for one of `bits`. `Where` is the `{M, F, A}` the
/// process is in, or `0`, which is all an exiting process reports.
fn sched_traces(
    actor: &Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    what: &str,
    bits: u32,
    exiting: bool,
) -> Vec<(RawWord, DetachedTerm, bool)> {
    let Some(cold) = actor.exec.cold_suspended.as_ref() else {
        return Vec::new();
    };
    let pid = actor.hot.pid;
    let tracers: Vec<_> = dreamvm_core_actor::tracers_with(cold, bits)
        .filter(|&(_, _, tracer)| tracer != pid)
        .collect();
    if tracers.is_empty() {
        return Vec::new();
    }
    let mut owner = RegionOwner::with_capacity(16, 0);
    let where_w = match current_mfa(actor, code_server).filter(|_| !exiting) {
        Some((m, f, a)) => {
            owner.reserve_young(4);
            let idx = owner.young_top;
            owner.young[idx] = RawWord::tuple_header(3);
            owner.young[idx + 1] = RawWord::atom(m);
            owner.young[idx + 2] = RawWord::atom(f);
            owner.young[idx + 3] = RawWord::small(i64::from(a));
            owner.young_top = idx + 4;
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
        }
        None => RawWord::small(0),
    };
    let what_w = RawWord::atom(atoms.intern(what));
    tracers
        .into_iter()
        .map(|(_, tflags, tracer)| {
            let payload = crate::trace_ops::build_trace_detached_on_owner(
                &mut owner,
                atoms,
                pid,
                tflags,
                &[what_w, where_w],
            );
            let has_sched = (tflags & dreamvm_core_actor::actor_trace_flags::TF_SCHED_NO) != 0;
            (tracer, payload, has_sched)
        })
        .collect()
}

/// Active multi-scheduler turn hooks threaded into `run_turn_with_kernel`.
pub struct KernelTurnCtx<'a> {
    pub dir: &'a PidSlotDirectory,
    pub gates: &'a mut u32,
    pub trap_exit: &'a mut bool,
    pub links: &'a mut Vec<RawWord, OriginAlloc<Processes>>,
    /// Monitors other processes hold on this one (`process_info(_, monitored_by)`).
    pub monitored_by: &'a [dreamvm_core_actor::MonitorEntry],
    pub events: &'a mut Vec<KernelTurnEvent>,
    pub terminate_self: Option<DetachedTerm>,
    pub default_young_cap: usize,
    pub default_old_cap: usize,
    pub total_reds_base: u64,
    pub turn_budget: u32,
    /// Set while a Rust home answers another process's `process_info`: its
    /// links, monitors, dictionary, mailbox and flags are its own, but it runs no
    /// BEAM code, so the items that describe BEAM execution come from its
    /// published telemetry.
    pub answering_for_rust_home: bool,
}

/// Emits a BEAM `!` / `erlang:send/2` message in exact causal order when running inside an
/// scheduler turn (`Pid` or `ALIAS_REF_FLAG` `HDR_LOCAL_REF`), or falls back to `env.outbox`.
///
/// Returns the reductions the message's copy costs the sender, which the caller charges.
pub fn emit_beam_send(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    dst: RawWord,
    msg: RawWord,
) -> Result<u32, u32> {
    emit_beam_send_ext(env, kctx, dst, msg, false)
}

pub fn emit_beam_send_ext(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    dst: RawWord,
    msg: RawWord,
    priority: bool,
) -> Result<u32, u32> {
    emit_beam_send_with_opts(env, kctx, dst, msg, priority, false, false)
        .map(|sent| sent.copy_reductions)
}

/// A send [`emit_beam_send_with_opts`] accepted.
pub struct SentMessage {
    /// What `erlang:send/3` answers: `ok`, `nosuspend` or `noconnect`.
    pub status: &'static str,
    /// The reductions copying the message costs the sender, which the caller charges.
    pub copy_reductions: u32,
}

impl SentMessage {
    const fn uncharged(status: &'static str) -> Self {
        Self {
            status,
            copy_reductions: 0,
        }
    }

    /// A send to another node on a scheduler with no distribution installed:
    /// the message goes nowhere, and `noconnect` reports that no connection
    /// was set up.
    const fn undistributed(noconnect: bool) -> Self {
        Self::uncharged(if noconnect { "noconnect" } else { "ok" })
    }
}

/// Whether a `noconnect` send to another node ends here: with no distribution
/// installed there is no connection to use, so it answers `noconnect` before
/// the send is traced, leaving the `seq_trace` clock where it was, as the
/// pinned OTP does for a node it will not connect to.
fn refuses_noconnect(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    noconnect: bool,
) -> bool {
    noconnect && (kctx.dir.subsystems().is_none() || env.atoms.is_none())
}

/// Words copied per reduction a sender pays (`ERTS_MSG_COPY_WORDS_PER_REDUCTION`,
/// [`dreamvm_core_actor::CONTEXT_REDS`] as a word count.
const CONTEXT_REDS: usize = dreamvm_core_actor::CONTEXT_REDS as usize;

/// Computes the reduction charge directly from the already-detached word count
/// (`0` for immediates, `SPACE_LITERAL` terms, and `< 64`-word messages;
/// `copied_words >> 6` capped at one time slice for large heap copies).
#[inline(always)]
fn copy_words_to_reductions(copied_words: usize) -> u32 {
    (copied_words >> 6).min(CONTEXT_REDS) as u32
}

fn own_queue_off_heap(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|c| c.off_heap_message_queue)
}

/// Detaches `word` out of `heap`, bounding the copy to the active isolate's remaining
/// memory quota (in words) when a quota is active. Records a `TotalBytes` hard refusal
/// on overflow before returning `Err(TermTooLarge)`.
fn detach_quota_bounded(
    heap: &mut RegionOwner,
    word: RawWord,
    share_literals: bool,
) -> Result<DetachedTerm, TermTooLarge> {
    if let Some(acct) = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone) {
        let max_words = acct.remaining_total_bytes() / size_of::<RawWord>();
        let res = if share_literals {
            DetachedTerm::from_owner_sharing_literals_within(heap, word, max_words)
        } else {
            DetachedTerm::from_owner_within(heap, word, max_words)
        };
        if res.is_err() {
            acct.record_total_bytes_refusal(
                acct.remaining_total_bytes()
                    .saturating_add(size_of::<RawWord>()),
                acct.total_live_bytes(),
            );
        }
        res
    } else if share_literals {
        Ok(DetachedTerm::from_owner_sharing_literals(heap, word))
    } else {
        Ok(DetachedTerm::from_owner(heap, word))
    }
}

/// Queues `msg` for the local process `target` and returns the copy reduction
/// charge derived directly from the detached word count (`0` second traversal).
/// `to` is the destination as written, which the send trace reports.
fn send_local_message(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    to: RawWord,
    target: RawWord,
    msg: RawWord,
    priority: bool,
) -> Result<u32, u32> {
    let (seq_token, target, msg) = crate::trace_ops::on_send(env, kctx, to, target, msg);
    let to_self = target == env.self_pid;
    if !to_self && !kctx.dir.is_alive(target) {
        return Ok(0);
    }
    let causal_token = if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0 {
        crate::provenance::prepare_causal_hop(
            env.cold_suspended,
            env.self_pid,
            target,
            kctx.dir,
            env.timer_wheel.current_ms.saturating_mul(1_000_000),
            "send",
        )
    } else {
        None
    };
    if to_self
        && !dreamvm_core_heap::quota::has_active_isolate_quota()
        && seq_token.is_none()
        && causal_token.is_none()
        && !priority
        && !own_queue_off_heap(env)
    {
        env.mailbox.hold_self_send(msg);
        kctx.events.push(KernelTurnEvent::HeldSelfSend { target });
        return Ok(0);
    }
    let Ok(payload) = detach_quota_bounded(env.heap, msg, true) else {
        let sys_limit = env
            .atoms
            .map_or(ATOM_BADARG, |atoms| atoms.intern("system_limit"));
        return Err(sys_limit);
    };
    let copy_reductions = copy_words_to_reductions(payload.heap_words());
    kctx.events.push(match (causal_token, seq_token) {
        (Some(causal_token), seq_token) => KernelTurnEvent::CausalSend {
            target,
            payload,
            seq_token,
            causal_token,
        },
        (None, Some(seq_token)) => KernelTurnEvent::TracedSend {
            target,
            payload,
            seq_token,
        },
        (None, None) => KernelTurnEvent::Send { target, payload },
    });
    Ok(copy_reductions)
}

const SOCKET_MON_SENTINEL_TAG: u64 = 0xFB;

#[inline]
fn pack_socket_mon_sentinel(slot_idx: u32, generation: u32) -> RawWord {
    RawWord(
        ((u64::from(slot_idx)) << 40)
            | ((u64::from(generation) & 0xFFFF_FFFF) << 8)
            | SOCKET_MON_SENTINEL_TAG,
    )
}

#[inline]
fn unpack_socket_mon_sentinel(w: RawWord) -> Option<(u32, u32)> {
    if w != RawWord::NIL && (w.0 & 0xFF) == SOCKET_MON_SENTINEL_TAG {
        let slot_idx = (w.0 >> 40) as u32;
        let generation = ((w.0 >> 8) & 0xFFFF_FFFF) as u32;
        Some((slot_idx, generation))
    } else {
        None
    }
}

/// The remote link `w` names when it is an external pid.
fn remote_link_of(heap: &RegionOwner, w: RawWord) -> Option<dreamvm_core_actor::RemoteLink> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let hdr = s.get(w.ptr_index())?.0;
        if (hdr & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_EXTERNAL_ID
            || dreamvm_core_word::HeaderWord(hdr).flags() & 0b11
                != dreamvm_core_heap::etf_wire::EXT_KIND_PID
        {
            return None;
        }
        Some(dreamvm_core_actor::RemoteLink {
            slot: dreamvm_core_word::NodeSlot(RawWord::header_payload(hdr) as u32),
            id_serial: s.get(w.ptr_index() + 1)?.0,
        })
    })
    .flatten()
}

fn external_id_kind_of(heap: &RegionOwner, w: RawWord) -> Option<u8> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let hdr = s.get(w.ptr_index())?.0;
        if (hdr & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_EXTERNAL_ID {
            return None;
        }
        Some(dreamvm_core_word::HeaderWord(hdr).flags() & 0b11)
    })
    .flatten()
}

/// The trace state before a remote send. A send that suspends on a busy
/// connection runs again once resumed, so it must not have traced or advanced
/// the sender's `seq_trace` clock the first time; OTP traces it once.
struct SendTraceMark {
    events: usize,
    seq: Option<(Option<dreamvm_core_actor::ActorSeqToken>, u64, u64)>,
}

impl SendTraceMark {
    fn take(env: &InterpTurnEnv<'_, '_>, kctx: &KernelTurnCtx<'_>) -> Self {
        Self {
            events: kctx.events.len(),
            seq: env
                .cold_suspended
                .as_ref()
                .map(|c| (c.seq_token, c.seq_trace_clock, c.seq_trace_lastcnt)),
        }
    }

    fn unless_suspended(
        self,
        env: &mut InterpTurnEnv<'_, '_>,
        kctx: &mut KernelTurnCtx<'_>,
        sent: Result<&'static str, u32>,
    ) -> Result<&'static str, u32> {
        if sent == Err(ERR_PORT_BUSY_PARK) {
            kctx.events.truncate(self.events);
            if let (Some((token, clock, lastcnt)), Some(cold)) =
                (self.seq, env.cold_suspended.as_mut())
            {
                cold.seq_token = token;
                cold.seq_trace_clock = clock;
                cold.seq_trace_lastcnt = lastcnt;
            }
        }
        sent
    }
}

/// The error `emit_beam_send` answers when a send to a busy port parked nothing: the
/// sender must suspend and re-execute the send once the port resumes it
/// (`ERTS_PORT_OP_BUSY` in `do_send`, `bif.c`). Callers that can park use
/// [`park_on_busy_port`]; the rest never see it because they do not send to ports.
pub const ERR_PORT_BUSY_PARK: u32 = dreamvm_core_actor::kernel::ERR_SENDER_SUSPENDED;

/// Parks the running process until its busy port resumes it, then re-runs the instruction at
/// `pc`. The port holds the process on its busy-waiter list.
pub fn park_on_busy_port(env: &mut InterpTurnEnv<'_, '_>, pc: usize, reds: u32) -> TurnOutcome {
    ensure_cold_state(env.cold_suspended).parked_on_busy_port = true;
    *env.pc = pc as u32;
    *env.reductions_left = reds;
    TurnOutcome::WAITING_RECV
}

fn port_send_status(sent: PortSend) -> Result<&'static str, u32> {
    match sent {
        PortSend::Done => Ok("ok"),
        PortSend::Suspend => Err(ERR_PORT_BUSY_PARK),
        PortSend::NoSuspend => Ok("nosuspend"),
    }
}

/// How a `Port ! Msg` ended.
enum PortSend {
    Done,
    /// The port is busy and the sender must wait.
    Suspend,
    /// The port is busy and the send asked for `nosuspend`.
    NoSuspend,
}

fn send_to_port_or_badsig(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    port: RawWord,
    msg: RawWord,
    nosuspend: bool,
) -> PortSend {
    let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) else {
        return PortSend::Done;
    };
    let Some(port_owner) = subs.port_connected_owner(port) else {
        return PortSend::Done;
    };
    // `do_send`'s `port_common` traces a live port by its id, before the command.
    let (_, _, msg) = crate::trace_ops::on_send(env, kctx, port, port, msg);
    let decoded = env
        .heap
        .with_turn_read(msg, |read, bw| {
            if read.tuple_arity(bw)? != 2 {
                return None;
            }
            let owner = read.tuple_element_1based(bw, 1)?.raw();
            let cmd = read.tuple_element_1based(bw, 2)?.raw();
            Some((owner, cmd))
        })
        .flatten();
    let mut handled_valid = false;
    if let Some((owner, cmd_w)) = decoded
        && owner == port_owner
    {
        if cmd_w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("close") {
            let profile = crate::trace_ops::before_port_signal(env, kctx, port);
            let _ = subs.port_close(port, owner, true, &mut crate::trace_ops::port_traces(kctx));
            if let Some(profile) = profile {
                profile.report(env, kctx, None);
            }
            handled_valid = true;
        } else if let Some((tag_a, arg_w)) = env
            .heap
            .with_turn_read(cmd_w, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.raw().as_atom()?,
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten()
        {
            match atoms.resolve(tag_a).as_deref() {
                Some("command") => {
                    // A busy port suspends the sender before it looks at the
                    // iodata (`erts_port_output`); bad iodata is a `badsig` once
                    // the port takes the command.
                    let bytes = crate::beam_ops::collect_iodata_turn(env.heap, arg_w);
                    let flags = if nosuspend {
                        dreamvm_core_actor::io_port_driver::PORT_CMD_FLAG_NOSUSPEND
                    } else {
                        0
                    };
                    let profile = crate::trace_ops::before_port_signal(env, kctx, port);
                    let res = subs.port_command(
                        port,
                        env.self_pid,
                        bytes.as_deref(),
                        flags,
                        &mut crate::trace_ops::port_traces(kctx),
                    );
                    if let Some(profile) = profile
                        && !matches!(
                            res,
                            Ok(PortCmdResult::BusySuspend | PortCmdResult::BusyFalse)
                        )
                    {
                        profile.report(env, kctx, None);
                    }
                    match res {
                        Ok(PortCmdResult::BusySuspend) => {
                            crate::trace_ops::monitor_busy_port(kctx, env.self_pid, port);
                            return PortSend::Suspend;
                        }
                        Ok(PortCmdResult::BusyFalse) => return PortSend::NoSuspend,
                        Ok(_) => {
                            kctx.dir
                                .statistics
                                .record_io_output(bytes.as_ref().map_or(0, Vec::len));
                            handled_valid = true;
                        }
                        Err(_) => {}
                    }
                }
                Some("connect") => {
                    let profile = crate::trace_ops::before_port_signal(env, kctx, port);
                    handled_valid = subs
                        .port_connect(
                            port,
                            owner,
                            arg_w,
                            true,
                            &mut crate::trace_ops::port_traces(kctx),
                        )
                        .is_ok();
                    if let Some(profile) = profile {
                        profile.report(env, kctx, None);
                    }
                }
                _ => {}
            }
        }
    }
    if !handled_valid {
        let badsig = DetachedTerm::immediate(RawWord::atom(atoms.intern("badsig")));
        kctx.events.push(KernelTurnEvent::PortExit {
            target: port_owner,
            port,
            reason: badsig,
        });
    }
    PortSend::Done
}

pub fn emit_beam_send_with_opts(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    dst: RawWord,
    msg: RawWord,
    priority: bool,
    noconnect: bool,
    nosuspend: bool,
) -> Result<SentMessage, u32> {
    let Some(kctx) = kctx else {
        if dst == env.self_pid {
            env.mailbox.push_back(msg);
            return Ok(SentMessage::uncharged("ok"));
        }
        env.outbox.push(OutboundMsg {
            from_pid: env.self_pid,
            target_pid: dst,
            payload: msg,
        });
        return Ok(SentMessage::uncharged("ok"));
    };

    if dst.as_pid().is_some() {
        let copy_reductions = send_local_message(env, kctx, dst, dst, msg, priority)?;
        return Ok(SentMessage {
            status: "ok",
            copy_reductions,
        });
    }
    if let Some(a_id) = dst.as_atom() {
        let Some(reg_target) = kctx.dir.whereis_name(a_id) else {
            return Err(ATOM_BADARG);
        };
        if reg_target.as_port().is_some() {
            return port_send_status(send_to_port_or_badsig(
                env, kctx, reg_target, msg, nosuspend,
            ))
            .map(SentMessage::uncharged);
        }
        let copy_reductions = send_local_message(env, kctx, dst, reg_target, msg, priority)?;
        return Ok(SentMessage {
            status: "ok",
            copy_reductions,
        });
    }
    if let Some(ref_id) = read_local_ref_id(env.heap, dst) {
        if (ref_id & ALIAS_REF_FLAG) == 0 {
            return Ok(SentMessage::uncharged("ok"));
        }
        let (seq_token, _, msg) = crate::trace_ops::on_send(env, kctx, dst, dst, msg);
        let prio = priority && (ref_id & ALIAS_PRIORITY_FLAG) != 0;
        let to_self = dreamvm_core_actor::alias_matches_pid(ref_id, env.self_pid);
        // An alias whose owner is gone copies nothing and charges 0 copy reductions.
        if !to_self && !kctx.dir.alias_owner_alive(ref_id) {
            return Ok(SentMessage::uncharged("ok"));
        }
        let causal_token = if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0 {
            let dst_pid = dreamvm_core_actor::unpack_alias_ref_id(ref_id)
                .map_or(RawWord::NIL, |(sc, sl, _)| RawWord::local_pid(sc, 0, sl));
            crate::provenance::prepare_causal_hop(
                env.cold_suspended,
                env.self_pid,
                dst_pid,
                kctx.dir,
                env.timer_wheel.current_ms.saturating_mul(1_000_000),
                "alias_reply",
            )
        } else {
            None
        };
        let Ok(det) = detach_quota_bounded(env.heap, msg, true) else {
            let sys_limit = env
                .atoms
                .map_or(ATOM_BADARG, |atoms| atoms.intern("system_limit"));
            return Err(sys_limit);
        };
        let copy_reductions = copy_words_to_reductions(det.heap_words());
        kctx.events.push(match (causal_token, seq_token) {
            (Some(ctok), sq) => KernelTurnEvent::CausalAliasSend {
                alias_ref: ref_id,
                payload: det,
                priority: prio,
                seq_token: sq,
                causal_token: ctok,
            },
            (None, Some(tok)) => KernelTurnEvent::TracedAliasSend {
                alias_ref: ref_id,
                payload: det,
                priority: prio,
                seq_token: tok,
            },
            (None, None) => KernelTurnEvent::AliasSend {
                alias_ref: ref_id,
                payload: det,
                priority: prio,
            },
        });
        return Ok(SentMessage {
            status: "ok",
            copy_reductions,
        });
    }
    if dst.as_port().is_some() {
        return port_send_status(send_to_port_or_badsig(env, kctx, dst, msg, nosuspend))
            .map(SentMessage::uncharged);
    }
    if let Some((reg_atom, node_atom)) = env
        .heap
        .with_turn_read(dst, |read, bw| {
            if read.tuple_arity(bw)? != 2 {
                return None;
            }
            let r = read.tuple_element_1based(bw, 1)?.as_atom()?;
            let n = read.tuple_element_1based(bw, 2)?.as_atom()?;
            Some((r, n))
        })
        .flatten()
    {
        let local_node = {
            let cur = kctx.dir.local_node_atom();
            if cur != 0 {
                cur
            } else {
                env.atoms.map_or(0, |a| a.intern("nonode@nohost"))
            }
        };
        if node_atom == local_node {
            if let Some(reg_target) = kctx.dir.whereis_name(reg_atom) {
                if reg_target.as_port().is_some() {
                    return port_send_status(send_to_port_or_badsig(
                        env, kctx, reg_target, msg, nosuspend,
                    ))
                    .map(SentMessage::uncharged);
                }
                let copy_reductions =
                    send_local_message(env, kctx, dst, reg_target, msg, priority)?;
                return Ok(SentMessage {
                    status: "ok",
                    copy_reductions,
                });
            }
            return Ok(SentMessage::uncharged("ok"));
        }
        if refuses_noconnect(env, kctx, noconnect) {
            return Ok(SentMessage::undistributed(true));
        }
        let before = SendTraceMark::take(env, kctx);
        let (seq_token, dst, msg) = crate::trace_ops::on_send(env, kctx, dst, dst, msg);
        if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
            if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0 {
                let hop = crate::provenance::prepare_causal_hop(
                    env.cold_suspended,
                    env.self_pid,
                    dst,
                    kctx.dir,
                    env.timer_wheel.current_ms.saturating_mul(1_000_000),
                    "dist_send_reg",
                );
                crate::provenance::stage_dist_causal_token(hop);
            }
            let sent = subs.dist_send_remote_reg(
                env.self_pid,
                reg_atom,
                node_atom,
                msg,
                noconnect,
                nosuspend,
                seq_token,
                env.heap,
                atoms,
            );
            crate::provenance::stage_dist_causal_token(None);
            return before
                .unless_suspended(env, kctx, sent)
                .map(SentMessage::uncharged);
        }
        return Ok(SentMessage::undistributed(noconnect));
    }
    if let Some(ext_kind) = external_id_kind_of(env.heap, dst) {
        let before = SendTraceMark::take(env, kctx);
        if ext_kind == dreamvm_core_heap::etf_wire::EXT_KIND_PID {
            if refuses_noconnect(env, kctx, noconnect) {
                return Ok(SentMessage::undistributed(true));
            }
            let (seq_token, dst, msg) = crate::trace_ops::on_send(env, kctx, dst, dst, msg);
            if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0 {
                    let hop = crate::provenance::prepare_causal_hop(
                        env.cold_suspended,
                        env.self_pid,
                        dst,
                        kctx.dir,
                        env.timer_wheel.current_ms.saturating_mul(1_000_000),
                        "dist_send_pid",
                    );
                    crate::provenance::stage_dist_causal_token(hop);
                }
                let sent = subs.dist_send_remote_pid(
                    env.self_pid,
                    dst,
                    msg,
                    noconnect,
                    nosuspend,
                    seq_token,
                    env.heap,
                    atoms,
                );
                crate::provenance::stage_dist_causal_token(None);
                return before
                    .unless_suspended(env, kctx, sent)
                    .map(SentMessage::uncharged);
            }
            return Ok(SentMessage::undistributed(noconnect));
        }
        if ext_kind == dreamvm_core_heap::etf_wire::EXT_KIND_REF {
            if refuses_noconnect(env, kctx, noconnect) {
                return Ok(SentMessage::undistributed(true));
            }
            let (seq_token, dst, msg) = crate::trace_ops::on_send(env, kctx, dst, dst, msg);
            if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                let sent = subs.dist_send_remote_alias(
                    env.self_pid,
                    dst,
                    msg,
                    noconnect,
                    nosuspend,
                    seq_token,
                    env.heap,
                    atoms,
                );
                return before
                    .unless_suspended(env, kctx, sent)
                    .map(SentMessage::uncharged);
            }
            return Ok(SentMessage::undistributed(noconnect));
        }
    }
    if crate::beam_ops::eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Reference, dst) {
        return Ok(SentMessage::uncharged("ok"));
    }
    Err(ATOM_BADARG)
}

/// Folds any pending self-targeted `Send` / `AliasSend` / exit signals emitted earlier in the
/// current turn into `env.mailbox` (`erts_proc_sig_fetch` equivalent for `BLoopRec` inner-queue
/// misses and `process_info(self(), messages | message_queue_len)`).
///
/// A self-targeted exit signal that terminates the process returns its exit reason. With
/// `allow_terminate == false` (introspection, which must not kill its caller) folding stops at
/// such a signal and it stays queued, with every later event, in its original order.
/// Returns `true` if `events` contains any self-targeted turn signal that
/// [`flush_self_turn_signals`] would fold into `self_pid`'s mailbox or exit state.
#[inline]
pub fn has_self_turn_events(self_pid: RawWord, events: &[KernelTurnEvent]) -> bool {
    if events.is_empty() {
        return false;
    }
    events.iter().any(|ev| match ev {
        KernelTurnEvent::HeldSelfSend { .. } => true,
        KernelTurnEvent::Exit { target, .. }
        | KernelTurnEvent::Send { target, .. }
        | KernelTurnEvent::TracedSend { target, .. }
        | KernelTurnEvent::CausalSend { target, .. } => *target == self_pid,
        KernelTurnEvent::AliasExit { alias_ref, .. }
        | KernelTurnEvent::AliasSend { alias_ref, .. }
        | KernelTurnEvent::TracedAliasSend { alias_ref, .. }
        | KernelTurnEvent::CausalAliasSend { alias_ref, .. } => {
            dreamvm_core_actor::alias_matches_pid(*alias_ref, self_pid)
        }
        _ => false,
    })
}

pub fn flush_self_turn_signals(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    allow_terminate: bool,
) -> Option<DetachedTerm> {
    if !has_self_turn_events(env.self_pid, kctx.events) {
        return None;
    }
    let self_pid = env.self_pid;
    let old_events = core::mem::take(kctx.events);
    let mut kept = Vec::with_capacity(old_events.len());
    let mut terminate: Option<DetachedTerm> = None;
    let mut iter = old_events.into_iter();
    while let Some(ev) = iter.next() {
        if terminate.is_some() {
            kept.push(ev);
            continue;
        }
        let self_exit = match &ev {
            KernelTurnEvent::Exit {
                target,
                reason,
                direct_kill,
            } if *target == self_pid => Some(fold_self_exit_verdict(
                env,
                kctx,
                reason,
                *direct_kill,
                None,
            )),
            KernelTurnEvent::AliasExit {
                alias_ref,
                reason,
                priority,
            } if dreamvm_core_actor::alias_matches_pid(*alias_ref, self_pid) => Some(
                fold_self_exit_verdict(env, kctx, reason, false, Some((*alias_ref, *priority))),
            ),
            _ => None,
        };
        if let Some(verdict) = self_exit {
            match verdict {
                SelfExitVerdict::Ignore => {}
                SelfExitVerdict::Message { priority } => {
                    let reason = match ev {
                        KernelTurnEvent::Exit { reason, .. }
                        | KernelTurnEvent::AliasExit { reason, .. } => reason,
                        _ => unreachable!("self exit verdicts come from exit events"),
                    };
                    push_self_exit_message(env, reason, priority);
                }
                SelfExitVerdict::Terminate(reason) => {
                    if allow_terminate {
                        terminate = Some(reason);
                    } else {
                        kept.push(ev);
                        kept.extend(iter.by_ref());
                        break;
                    }
                }
            }
            continue;
        }
        match ev {
            KernelTurnEvent::Send { target, payload } if target == self_pid => {
                if !admit_self_mailbox_enqueue(env) {
                    continue;
                }
                let msg_w = env.materialize_message(payload);
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_word_32(env.heap, msg_w);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                trace_self_receive(env, kctx, &mut kept, msg_w);
                env.mailbox.push_back(msg_w);
            }
            KernelTurnEvent::HeldSelfSend { .. } => {
                if let Some(msg_w) = env.mailbox.take_self_send() {
                    if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                        let msg_fp32 = crate::provenance::fingerprint_word_32(env.heap, msg_w);
                        kept.push(KernelTurnEvent::FlightSend {
                            target: self_pid,
                            msg_fp32,
                        });
                    }
                    trace_self_receive(env, kctx, &mut kept, msg_w);
                    env.mailbox.push_back(msg_w);
                }
            }
            KernelTurnEvent::TracedSend {
                target,
                payload,
                seq_token,
            } if target == self_pid => {
                if !admit_self_mailbox_enqueue(env) {
                    continue;
                }
                let msg_w = env.materialize_message(payload);
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_word_32(env.heap, msg_w);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                trace_self_receive(env, kctx, &mut kept, msg_w);
                env.mailbox.push_back_with_seq(msg_w, Some(seq_token));
            }
            KernelTurnEvent::CausalSend {
                target,
                payload,
                seq_token,
                causal_token,
            } if target == self_pid => {
                if !admit_self_mailbox_enqueue(env) {
                    continue;
                }
                let msg_w = env.materialize_message(payload);
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_word_32(env.heap, msg_w);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                trace_self_receive(env, kctx, &mut kept, msg_w);
                env.mailbox
                    .push_back_with_seq_and_causal(msg_w, seq_token, Some(causal_token));
            }
            KernelTurnEvent::AliasSend {
                alias_ref,
                payload,
                priority,
            } if dreamvm_core_actor::alias_matches_pid(alias_ref, self_pid) => {
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                fold_self_alias_signal(
                    env, kctx, &mut kept, alias_ref, payload, priority, None, None,
                );
            }
            KernelTurnEvent::TracedAliasSend {
                alias_ref,
                payload,
                priority,
                seq_token,
            } if dreamvm_core_actor::alias_matches_pid(alias_ref, self_pid) => {
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                fold_self_alias_signal(
                    env,
                    kctx,
                    &mut kept,
                    alias_ref,
                    payload,
                    priority,
                    Some(seq_token),
                    None,
                );
            }
            KernelTurnEvent::CausalAliasSend {
                alias_ref,
                payload,
                priority,
                seq_token,
                causal_token,
            } if dreamvm_core_actor::alias_matches_pid(alias_ref, self_pid) => {
                if (*kctx.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    kept.push(KernelTurnEvent::FlightSend {
                        target: self_pid,
                        msg_fp32,
                    });
                }
                fold_self_alias_signal(
                    env,
                    kctx,
                    &mut kept,
                    alias_ref,
                    payload,
                    priority,
                    seq_token,
                    Some(causal_token),
                );
            }
            other => kept.push(other),
        }
    }
    *kctx.events = kept;
    terminate
}

/// The `'receive'` trace event for a message a process sent itself, queued among the
/// turn's remaining events so it reaches the tracer in order.
fn trace_self_receive(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    kept: &mut Vec<KernelTurnEvent>,
    msg_w: RawWord,
) {
    if (*kctx.gates & gate_bits::TRACE_SEND_RECV) == 0 {
        return;
    }
    let Some(atoms) = env.atoms else {
        return;
    };
    env.saved_words.push(msg_w);
    let events = crate::trace_ops::build_receive_trace(
        env.heap,
        env.cold_suspended.as_deref(),
        atoms,
        kctx.dir,
        kept,
        env.self_pid,
        env.self_pid,
        msg_w,
    );
    let _ = env.saved_words.pop();
    for (tracer, payload, has_scheduler_id) in events {
        kept.push(KernelTurnEvent::TraceDeliver {
            tracer,
            payload,
            has_scheduler_id: Some(has_scheduler_id),
        });
    }
}

/// How a self-addressed exit signal folds (`handle_exit_signal` with `normal_kills == 0`).
enum SelfExitVerdict {
    Ignore,
    Message { priority: bool },
    Terminate(DetachedTerm),
}

fn fold_self_exit_verdict(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    reason: &DetachedTerm,
    direct_kill: bool,
    alias: Option<(u64, bool)>,
) -> SelfExitVerdict {
    let mut priority = false;
    if let Some((alias_ref, prio_opt)) = alias {
        let active = env
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.active_aliases.contains(&alias_ref));
        if !active {
            return SelfExitVerdict::Ignore;
        }
        priority = prio_opt && (alias_ref & ALIAS_PRIORITY_FLAG) != 0;
    }
    if direct_kill || reason.as_atom() == Some(kctx.dir.atom_kill) {
        return SelfExitVerdict::Terminate(DetachedTerm::immediate(RawWord::atom(
            kctx.dir.atom_killed,
        )));
    }
    if *kctx.trap_exit {
        SelfExitVerdict::Message { priority }
    } else if reason.as_atom() == Some(ATOM_NORMAL) {
        SelfExitVerdict::Ignore
    } else {
        SelfExitVerdict::Terminate(reason.clone())
    }
}

fn push_self_exit_message(env: &mut InterpTurnEnv<'_, '_>, reason: DetachedTerm, priority: bool) {
    let reason_w = reason.materialize_into(env.heap);
    let tup = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(dreamvm_core_word::ATOM_EXIT_UPPER),
            env.self_pid,
            reason_w,
        ],
    );
    if priority {
        env.mailbox
            .push_priority_with_seq(*env.msg_head, env.save_cursor, tup, None);
    } else {
        env.mailbox.push_back(tup);
    }
}

/// Clears `link/2`'s `priority` flag on the caller's link to `other`.
fn take_turn_prio_link(env: &mut InterpTurnEnv<'_, '_>, other: RawWord) {
    if let Some(cold) = env.cold_suspended.as_mut() {
        cold.prio_links.retain(|&p| p != other);
    }
}

/// Parses a `[priority]` option list (`erts_link_opts`, `send_exit_signal_bif`). Returns
/// `Some(priority)` for a proper list of `priority` atoms and `None` (OTP's `badopt`) otherwise.
fn parse_priority_opts(env: &InterpTurnEnv<'_, '_>, opts: RawWord) -> Option<bool> {
    let items = unpack_proper_list(env.heap, opts)?;
    let priority_atom = env.atoms?.intern("priority");
    let mut priority = false;
    for item in items {
        if item.as_atom() != Some(priority_atom) {
            return None;
        }
        priority = true;
    }
    Some(priority)
}

/// Queues the caller's own `{'EXIT', Target, noproc}` for a link to a closed port, ahead of
/// ordinary mail when the link asked for `priority`.
fn push_link_exit_noproc(
    env: &mut InterpTurnEnv<'_, '_>,
    target: RawWord,
    noproc: u32,
    priority: bool,
) {
    let tup = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(dreamvm_core_word::ATOM_EXIT_UPPER),
            target,
            RawWord::atom(noproc),
        ],
    );
    if priority {
        env.mailbox
            .push_priority(*env.msg_head, env.save_cursor, tup);
    } else {
        env.mailbox.push_back(tup);
    }
}

/// `erlang:link/1,2` (`link_opt`, `erts/emulator/beam/bif.c`).
fn eval_link_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let target = env.regs[0];
    let opts = if arity == 2 {
        env.regs[1]
    } else {
        RawWord::nil()
    };
    let args = [target, opts];
    let args = &args[..arity as usize];
    let erl_a = env.atoms.map_or(0, |a| a.intern("erlang"));
    let lnk_a = env.atoms.map_or(0, |a| a.intern("link"));
    // `link_opt` reports the attempt to a `procs` tracer before validating anything.
    crate::trace_ops::emit_proc_trace_event(env, kctx, "link", target);
    let Some(priority) = parse_priority_opts(env, opts) else {
        return Err(raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            lnk_a,
            args,
            Some("erl_erts_errors"),
            Some("badopt"),
        ));
    };
    let set_prio = |env: &mut InterpTurnEnv<'_, '_>| {
        if priority {
            let cold = ensure_cold_state(env.cold_suspended);
            if !cold.prio_links.contains(&target) {
                cold.prio_links.push(target);
            }
        } else {
            take_turn_prio_link(env, target);
        }
    };
    if target.as_port().is_some() {
        // Only a new link reaches the port (`erts_port_link`).
        let new_link = !kctx.links.contains(&target);
        let profile = crate::trace_ops::before_port_signal(env, kctx, target).filter(|_| new_link);
        let res = kctx.dir.subsystems().map_or(Err(ATOM_BADARG), |s| {
            s.link_port(
                target,
                env.self_pid,
                &mut crate::trace_ops::port_traces(kctx),
            )
        });
        if let Some(profile) = profile {
            profile.report(env, kctx, Some(pc));
        }
        return match res {
            Ok(()) => {
                // The caller's side of the link is recorded at once; the `Link` signal the
                // port host sends is idempotent.
                if !kctx.links.contains(&target) {
                    kctx.links.push(target);
                }
                set_prio(env);
                Ok(RawWord::atom(ATOM_TRUE))
            }
            // A closed port: a trapping caller gets its own `{'EXIT', Port, noproc}`, a
            // priority message when the call asked for one, and no link remains.
            Err(err_a) if err_a == kctx.dir.atom_noproc && *kctx.trap_exit => {
                push_link_exit_noproc(env, target, kctx.dir.atom_noproc, priority);
                Ok(RawWord::atom(ATOM_TRUE))
            }
            Err(err_a) => Err(raise_bif_error_with_frame(
                env,
                pc,
                reds,
                RawWord::atom(err_a),
                erl_a,
                lnk_a,
                args,
                Some("erl_erts_errors"),
            )),
        };
    }
    if external_port_names_this_node(env, kctx, target) {
        // Another incarnation of this node's port: answered like a closed one.
        if !*kctx.trap_exit {
            return Err(raise_bif_error_with_frame(
                env,
                pc,
                reds,
                RawWord::atom(kctx.dir.atom_noproc),
                erl_a,
                lnk_a,
                args,
                Some("erl_erts_errors"),
            ));
        }
        push_link_exit_noproc(env, target, kctx.dir.atom_noproc, priority);
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    if let Some(link) = remote_link_of(env.heap, target) {
        if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms)
            && let Err(err_a) =
                subs.dist_link_remote(env.self_pid, target, *kctx.trap_exit, env.heap, atoms)
        {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(err_a),
            ));
        }
        let cold = ensure_cold_state(env.cold_suspended);
        if !cold.remote_links.contains(&link) {
            cold.remote_links.push(link);
        }
        if priority {
            if !cold.prio_remote_links.contains(&link) {
                cold.prio_remote_links.push(link);
            }
        } else {
            cold.prio_remote_links.retain(|&l| l != link);
        }
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    if target.as_pid().is_none() {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            lnk_a,
            args,
            Some("erl_erts_errors"),
        ));
    }
    if target == env.self_pid {
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    if !kctx.dir.is_alive(target) && !*kctx.trap_exit {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(kctx.dir.atom_noproc),
            erl_a,
            lnk_a,
            args,
            Some("erl_erts_errors"),
        ));
    }
    set_prio(env);
    if !kctx.links.contains(&target) {
        kctx.links.push(target);
        // A `set_on_link` tracer reaches the target just ahead of the link.
        if target.as_pid().is_some()
            && let Some(cold) = env.cold_suspended.as_deref_mut()
        {
            let inherited = dreamvm_core_actor::take_link_trace(cold);
            note_inherited_tracers(kctx.dir, target, &inherited);
            for t in inherited {
                kctx.events.push(KernelTurnEvent::SetTrace {
                    target,
                    session: t.session,
                    how: true,
                    mask: t.flags,
                    explicit_tracer: Some(t.tracer),
                    acknowledge: false,
                });
            }
        }
        kctx.events.push(KernelTurnEvent::Link { target });
    }
    Ok(RawWord::atom(ATOM_TRUE))
}

/// `erlang:exit/2,3` and `erlang:exit_signal/2,3` (`send_exit_signal_bif`,
/// `erts/emulator/beam/bif.c`). `exit2` selects `exit/2,3`'s self-suicide quirk: a process
/// sending `normal` (while not trapping) or `kill` to itself terminates before the BIF returns.
fn eval_send_exit_signal_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    exit2: bool,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let target = env.regs[0];
    let reason = env.regs[1];
    let opts = if arity == 3 {
        env.regs[2]
    } else {
        RawWord::nil()
    };
    let args = [target, reason, opts];
    let args = &args[..arity as usize];
    let erl_a = env.atoms.map_or(0, |a| a.intern("erlang"));
    let fun_a = env
        .atoms
        .map_or(0, |a| a.intern(if exit2 { "exit" } else { "exit_signal" }));
    let Some(priority) = parse_priority_opts(env, opts) else {
        return Err(raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            fun_a,
            args,
            Some("erl_erts_errors"),
            Some("badopt"),
        ));
    };
    let is_kill = reason == RawWord::atom(kctx.dir.atom_kill);
    if target.as_pid().is_some() {
        if target == env.self_pid && exit2 && (is_kill || !*kctx.trap_exit) {
            kctx.terminate_self = Some(if is_kill {
                DetachedTerm::immediate(RawWord::atom(kctx.dir.atom_killed))
            } else {
                DetachedTerm::from_owner(env.heap, reason)
            });
            *env.pc = pc as u32;
            *env.reductions_left = reds;
            return Err(Err(TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)));
        }
        kctx.events.push(KernelTurnEvent::Exit {
            target,
            reason: DetachedTerm::from_owner(env.heap, reason),
            direct_kill: is_kill,
        });
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    // A port of this node's earlier incarnation names nothing: the signal is sent
    // and lost (`exit_2` accepts any port of a known node).
    if external_id_kind_of(env.heap, target) == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PORT)
        && external_names_this_node(env, kctx, target)
    {
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    if let Some(ref_id) = read_local_ref_id(env.heap, target) {
        // Only an active alias reacts; any other local reference names no process.
        if (ref_id & ALIAS_REF_FLAG) != 0 {
            kctx.events.push(KernelTurnEvent::AliasExit {
                alias_ref: ref_id,
                reason: DetachedTerm::from_owner(env.heap, reason),
                priority,
            });
        }
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    if target.as_port().is_some() {
        // `erts_deliver_port_exit` (io.c): the port terminates with `Reason`, `normal`
        // included; the port host turns `kill` into an immediate `killed`.
        if let Some(subs) = kctx.dir.subsystems() {
            let reason = DetachedTerm::from_owner(env.heap, reason);
            let profile = crate::trace_ops::before_port_signal(env, kctx, target);
            let _ = subs.port_exit(
                target,
                env.self_pid,
                &reason,
                &mut crate::trace_ops::port_traces(kctx),
            );
            if let Some(profile) = profile {
                profile.report(env, kctx, Some(pc));
            }
        }
        return Ok(RawWord::atom(ATOM_TRUE));
    }
    match external_id_kind_of(env.heap, target) {
        Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID) => {
            if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                let _ = subs.dist_exit_remote(env.self_pid, target, reason, env.heap, atoms);
            }
            Ok(RawWord::atom(ATOM_TRUE))
        }
        // A remote alias: the exit goes to its node as an alias-targeted exit signal.
        Some(dreamvm_core_heap::etf_wire::EXT_KIND_REF) => {
            if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                let _ = subs.dist_exit_remote(env.self_pid, target, reason, env.heap, atoms);
            }
            Ok(RawWord::atom(ATOM_TRUE))
        }
        _ if crate::beam_ops::eval_type_test(
            env.heap,
            dreamvm_core_code::TypeTestKind::Reference,
            target,
        ) =>
        {
            Ok(RawWord::atom(ATOM_TRUE))
        }
        _ => Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            fun_a,
            args,
            Some("erl_erts_errors"),
        )),
    }
}

/// Runs pending resource finalizers through the host's hook (which also runs native
/// destructor callbacks), or directly when no host hooks are installed.
fn drain_resource_finalizers(
    dir: &PidSlotDirectory,
    resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
) {
    dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| match dir.subsystems() {
        Some(subs) => subs.drain_resource_finalizers(resources),
        None => {
            let _ = resources.drain_finalizers();
        }
    });
}

#[derive(Clone, Copy)]
struct ClusterFastAtoms {
    atoms_id: u64,
    // Hot kernel BIF function names on `erlang`
    f_monitor: u32,
    f_demonitor: u32,
    f_send: u32,
    f_bang: u32,
    f_alias: u32,
    f_unalias: u32,
    f_link: u32,
    f_unlink: u32,
    // Hot option atoms for `monitor/3`, `demonitor/2`, `alias/1`, `send/3`
    monitor: MonitorOptAtoms,
    o_reply: u32,
    o_flush: u32,
    o_info: u32,
    o_noconnect: u32,
    o_nosuspend: u32,
}

impl ClusterFastAtoms {
    const fn empty() -> Self {
        Self {
            atoms_id: 0,
            f_monitor: u32::MAX,
            f_demonitor: u32::MAX,
            f_send: u32::MAX,
            f_bang: u32::MAX,
            f_alias: u32::MAX,
            f_unalias: u32::MAX,
            f_link: u32::MAX,
            f_unlink: u32::MAX,
            monitor: MonitorOptAtoms::NONE,
            o_reply: u32::MAX,
            o_flush: u32::MAX,
            o_info: u32::MAX,
            o_noconnect: u32::MAX,
            o_nosuspend: u32::MAX,
        }
    }

    #[cold]
    #[inline(never)]
    fn populate(&mut self, atoms: &AtomTable) {
        self.atoms_id = atoms.table_id();
        self.f_monitor = atoms.intern("monitor");
        self.f_demonitor = atoms.intern("demonitor");
        self.f_send = atoms.intern("send");
        self.f_bang = atoms.intern("!");
        self.f_alias = atoms.intern("alias");
        self.f_unalias = atoms.intern("unalias");
        self.f_link = atoms.intern("link");
        self.f_unlink = atoms.intern("unlink");
        self.monitor = MonitorOptAtoms::intern(atoms);
        self.o_reply = atoms.intern("reply");
        self.o_flush = atoms.intern("flush");
        self.o_info = atoms.intern("info");
        self.o_noconnect = atoms.intern("noconnect");
        self.o_nosuspend = atoms.intern("nosuspend");
    }

    #[inline(always)]
    fn get(atoms: &AtomTable) -> Self {
        let id = atoms.table_id();
        CLUSTER_FAST_ATOMS.with(|cell| {
            let mut cur = cell.get();
            if cur.atoms_id != id {
                cur.populate(atoms);
                cell.set(cur);
            }
            cur
        })
    }
}

thread_local! {
    static CLUSTER_FAST_ATOMS: std::cell::Cell<ClusterFastAtoms> = const {
        std::cell::Cell::new(ClusterFastAtoms::empty())
    };
}

/// O(1) zero-`AtomTable`-lock kernel BIF dispatch for hot `erlang` process/message BIFs.
#[inline]
pub(crate) fn try_eval_kernel_bif_by_atom(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
    fun_atom: u32,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    let fa = ClusterFastAtoms::get(atoms);
    let fname = if fun_atom == fa.f_monitor && (arity == 2 || arity == 3) {
        "monitor"
    } else if fun_atom == fa.f_demonitor && (arity == 1 || arity == 2) {
        "demonitor"
    } else if fun_atom == fa.f_send && (arity == 2 || arity == 3) {
        "send"
    } else if fun_atom == fa.f_bang && arity == 2 {
        "!"
    } else if fun_atom == fa.f_alias && (arity == 0 || arity == 1) {
        "alias"
    } else if fun_atom == fa.f_unalias && arity == 1 {
        "unalias"
    } else if fun_atom == fa.f_link && (arity == 1 || arity == 2) {
        "link"
    } else if fun_atom == fa.f_unlink && arity == 1 {
        "unlink"
    } else {
        return None;
    };
    try_eval_kernel_bif(env, kctx, pc, reds, fname, arity)
}

#[inline]
fn admit_self_mailbox_enqueue(env: &InterpTurnEnv<'_, '_>) -> bool {
    if !dreamvm_core_heap::quota::has_active_isolate_quota() {
        return true;
    }
    let unread = env.mailbox.unread_len(*env.msg_head);
    dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        acct.check_mailbox_enqueue(env.self_pid.0, unread)
    })
    .unwrap_or(true)
}

/// Publishes whether the running process still takes priority messages, after
/// it dropped a priority alias, link or monitor mid-turn.
fn publish_priority_messages(env: &InterpTurnEnv<'_, '_>, dir: &PidSlotDirectory) {
    let enabled = env
        .cold_suspended
        .as_deref()
        .is_some_and(dreamvm_core_actor::ColdSuspendedState::priority_messages);
    if !enabled && let Some(slot) = dir.slot_for_pid(env.self_pid) {
        slot.proc_flags_bits.fetch_and(
            !dreamvm_core_actor::PROC_FLAG_PRIORITY_MESSAGES,
            Ordering::Release,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn fold_self_alias_signal(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    kept: &mut Vec<KernelTurnEvent>,
    alias_ref: u64,
    payload: DetachedTerm,
    priority: bool,
    seq_token: Option<dreamvm_core_actor::DetachedSeqTraceToken>,
    causal_token: Option<Box<dreamvm_core_actor::CausalToken>>,
) {
    if dreamvm_core_heap::quota::has_active_isolate_quota() {
        let is_active = env
            .cold_suspended
            .as_ref()
            .is_some_and(|cold| cold.active_aliases.contains(&alias_ref));
        if !is_active || !admit_self_mailbox_enqueue(env) {
            return;
        }
    }
    let accepted = if let Some(cold) = env.cold_suspended.as_mut()
        && let Some(pos) = cold.active_aliases.iter().position(|&r| r == alias_ref)
    {
        if (alias_ref & dreamvm_core_actor::ALIAS_ONESHOT_REPLY_FLAG) != 0 {
            cold.active_aliases.swap_remove(pos);
            if let Some(mpos) = cold
                .monitor_reply_demonitor
                .iter()
                .position(|&(r, _)| r == alias_ref)
            {
                let (_, target_pid) = cold.monitor_reply_demonitor.swap_remove(mpos);
                // The reply removes the monitor as `demonitor/1` would.
                cold.outbound_monitors
                    .retain(|m| m.monitor_ref != alias_ref);
                cold.prio_monitors.retain(|&r| r != alias_ref);
                cold.monitor_tags.retain(|(r, _)| *r != alias_ref);
                cold.flushed_monitors.insert(alias_ref);
                kept.push(KernelTurnEvent::Demonitor {
                    target: target_pid,
                    monitor_ref: alias_ref,
                });
            }
            if (alias_ref & ALIAS_PRIORITY_FLAG) != 0 {
                publish_priority_messages(env, kctx.dir);
            }
        }
        true
    } else {
        false
    };
    if !accepted {
        return;
    }
    let msg_w = env.materialize_message(payload);
    trace_self_receive(env, kctx, kept, msg_w);
    if priority && (alias_ref & ALIAS_PRIORITY_FLAG) != 0 {
        env.mailbox.push_priority_with_seq_and_causal(
            *env.msg_head,
            env.save_cursor,
            msg_w,
            seq_token,
            causal_token,
        );
    } else {
        env.mailbox
            .push_back_with_seq_and_causal(msg_w, seq_token, causal_token);
    }
}

/// Evaluates `erlang:*` concurrency/signal BIFs when `KernelTurnCtx` is present.
pub fn try_eval_kernel_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    match (fname, arity) {
        ("process_flag", 2) => {
            let flag = env.regs[0];
            let sensitive = flag == RawWord::atom(env.atoms?.intern("sensitive"));
            let scheduler = flag == RawWord::atom(env.atoms?.intern("scheduler"));
            let result = eval_process_flag(env, kctx, pc, *reds);
            // Setting `sensitive` spends the slice, so the process is scheduled
            // out before it runs on (`BIF_RET2(old_value, CONTEXT_REDS)`, bif.c). A turn
            // budget above the default slice is spent whole, so the yield still happens.
            if sensitive && result.is_ok() {
                let slice = u64::from(kctx.turn_budget).max(CONTEXT_REDS as u64);
                crate::beam_ops::charge_reductions(env, reds, slice);
            }
            // A binding to another scheduler yields, and the process runs on from
            // the call on that scheduler (`ERTS_BIF_YIELD_RETURN_X`, bif.c): the
            // scheduler moves it when the turn ends.
            if scheduler
                && result.is_ok()
                && env
                    .cold_suspended
                    .as_ref()
                    .and_then(|cold| cold.bound_scheduler.checked_sub(1))
                    .is_some_and(|dest| kctx.dir.running_scheduler(env.self_pid) != Some(dest))
            {
                *reds = 0;
            }
            Some(result)
        }
        ("process_flag", 3) => Some(eval_process_flag_3(env, kctx, pc, *reds)),
        ("process_info", 1) | ("process_info", 2) => {
            Some(eval_process_info(env, kctx, pc, reds, arity))
        }
        ("hibernate", 3) => Some(eval_hibernate(env, kctx, pc, reds)),
        ("list_to_port", 1) => {
            // `make_internal_port(num)`: the number names the port, live or not.
            let port = parse_port_text(env.heap, env.regs[0]).and_then(RawWord::port_from_number);
            Some(match port {
                Some(port) => Ok(port),
                None => Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )),
            })
        }
        ("processes", 0) => {
            let pids = kctx.dir.all_live_pids();
            let mut list = RawWord::nil();
            for p in pids.into_iter().rev() {
                env.saved_words.push(list);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, p, prev);
            }
            Some(Ok(list))
        }
        ("is_process_alive", 1) => {
            let p = env.regs[0];
            // A pid of this node's earlier incarnation is no live process.
            if external_id_kind_of(env.heap, p) == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID)
                && external_names_this_node(env, kctx, p)
            {
                return Some(Ok(RawWord::atom(ATOM_FALSE)));
            }
            if p.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            // A re-run call takes the reply its ordered request produced.
            if p != env.self_pid
                && let Some(reply) = env
                    .cold_suspended
                    .as_mut()
                    .and_then(|c| c.process_info_reply.take())
            {
                let reply_w = reply.materialize_into(env.heap);
                return Some(Ok(bool_word(reply_w != RawWord::atom(ATOM_UNDEFINED))));
            }
            // `is_process_alive_1` answers after the signals this process already
            // sent the target (an exit among them may end it), so a target this turn
            // signalled is asked with a request ordered behind them.
            let signalled = p != env.self_pid
                && kctx.events.iter().any(|ev| ev.target() == Some(p))
                && kctx.dir.is_alive(p)
                && kctx
                    .dir
                    .slot_for_pid(p)
                    .is_some_and(|slot| slot.native_state().is_none());
            if signalled {
                let cold = ensure_cold_state(env.cold_suspended);
                if cold.process_info_wait.is_none() {
                    cold.process_info_wait = Some(p);
                    let registered_name = env.atoms.map_or(0, |a| a.intern("registered_name"));
                    kctx.events.push(KernelTurnEvent::TargetRequest {
                        target: p,
                        signal: SignalEnvelope::ProcessInfoRequest {
                            requester: env.self_pid,
                            items: DetachedTerm::immediate(RawWord::atom(registered_name)),
                            arity: 2,
                        },
                        dead_reply: None,
                    });
                }
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Some(Err(Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: PROCESS_INFO_WAIT_TRAP,
                })));
            }
            Some(Ok(bool_word(kctx.dir.is_alive(p))))
        }
        ("spawn", 1) | ("spawn_link", 1) | ("spawn_monitor", 1) => {
            let do_link = fname == "spawn_link";
            let do_mon = fname == "spawn_monitor";
            let fun_w = env.regs[0];
            let valid = if do_link || do_mon {
                crate::beam_ops::eval_is_function2(
                    env.heap,
                    fun_w,
                    RawWord::small(0),
                    env.module,
                    env.code_server,
                )
            } else {
                is_spawn_fun_or_mf(env.heap, fun_w)
            };
            if !valid {
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    None,
                )));
            }
            let opts = SpawnOpts {
                link: do_link.then_some(false),
                monitor: do_mon.then(MonitorOpts::default),
                ..SpawnOpts::new(kctx.default_young_cap)
            };
            let (code, term) = spawned_fun(env, fun_w);
            let call = SpawnCall {
                code,
                term,
                opts,
                opts_term: None,
                is_request: false,
            };
            Some(spawn_process(env, kctx, pc, *reds, call))
        }
        ("spawn_opt", 2) => {
            let fun_w = env.regs[0];
            // `spawn_opt/2` checks the callable before reading the options.
            if !is_spawn_fun_or_mf(env.heap, fun_w) {
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    None,
                )));
            }
            let (code, term) = spawned_fun(env, fun_w);
            let opts_w = env.regs[1];
            let Some(opts) = parse_spawn_opts(env, kctx, opts_w, false).filter(|o| !o.bad) else {
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                )));
            };
            let call = SpawnCall {
                code,
                term,
                opts,
                opts_term: Some(opts_w),
                is_request: false,
            };
            Some(spawn_process(env, kctx, pc, *reds, call))
        }
        ("spawn", 3) | ("spawn_link", 3) | ("spawn_monitor", 3) => {
            let opts = SpawnOpts {
                link: (fname == "spawn_link").then_some(false),
                monitor: (fname == "spawn_monitor").then(MonitorOpts::default),
                ..SpawnOpts::new(kctx.default_young_cap)
            };
            Some(spawn_mfa(env, kctx, pc, *reds, opts, None))
        }
        ("spawn_opt", 4) => {
            let opts_w = env.regs[3];
            let Some(opts) = parse_spawn_opts(env, kctx, opts_w, false).filter(|o| !o.bad) else {
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                )));
            };
            Some(spawn_mfa(env, kctx, pc, *reds, opts, Some(opts_w)))
        }
        ("link", 1 | 2) => Some(eval_link_bif(env, kctx, pc, *reds, arity)),
        ("resume_process", 1) => Some(eval_resume_process_bif(env, kctx, pc, *reds)),
        ("unlink", 1) => {
            let target = env.regs[0];
            // `unlink_1` reports the call to a `procs` tracer before looking at its argument.
            crate::trace_ops::emit_proc_trace_event(env, kctx, "unlink", target);
            if let Some(cold) = env.cold_suspended.as_mut() {
                cold.prio_links.retain(|&p| p != target);
            }
            if target.as_port().is_some() {
                // Only an existing link sends the port an unlink (`erts_port_unlink`).
                let linked = kctx.links.contains(&target);
                let profile =
                    crate::trace_ops::before_port_signal(env, kctx, target).filter(|_| linked);
                if let Some(subs) = kctx.dir.subsystems() {
                    let _ = subs.unlink_port(
                        target,
                        env.self_pid,
                        &mut crate::trace_ops::port_traces(kctx),
                    );
                }
                if let Some(profile) = profile {
                    profile.report(env, kctx, Some(pc));
                }
                kctx.links.retain(|&w| w != target);
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            if let Some(link) = remote_link_of(env.heap, target) {
                if let Some(cold) = env.cold_suspended.as_mut() {
                    cold.remote_links.retain(|&l| l != link);
                    cold.prio_remote_links.retain(|&l| l != link);
                }
                if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                    let _ = subs.dist_unlink_remote(env.self_pid, target, env.heap, atoms);
                }
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            if target.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            if target != env.self_pid {
                kctx.links.retain(|&p| p != target);
                take_turn_prio_link(env, target);
                kctx.events.push(KernelTurnEvent::Unlink { target });
            }
            Some(Ok(RawWord::atom(ATOM_TRUE)))
        }
        ("monitor", 2) | ("monitor", 3) => {
            let kind = env.regs[0];
            let raw_target = env.regs[1];
            // `monitor_3` parses the options before `monitor` looks at the type (bif.c).
            let opts = if arity == 2 {
                MonitorOpts::default()
            } else if let Some(opts) = env.atoms.and_then(|atoms| {
                let atoms = ClusterFastAtoms::get(atoms).monitor;
                parse_monitor_opts(env.heap, &atoms, env.regs[2])
            }) {
                opts
            } else {
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                )));
            };
            let down_tag = opts
                .tag
                .unwrap_or(RawWord::atom(dreamvm_core_word::ATOM_DOWN));
            if kind != RawWord::atom(ATOM_PROCESS) {
                if kind == RawWord::atom(ATOM_PORT) {
                    // `monitor(port, Port | Name | {Name, LocalNode})` (`monitor_2` in bif.c).
                    // A name resolves now; one that names no port gets an immediate
                    // `noproc` DOWN whose object is `{Name, Node}`.
                    let name = if raw_target.as_port().is_some() {
                        0
                    } else if let Some(name) = raw_target.as_atom() {
                        name
                    } else if let Some(name) = env
                        .heap
                        .with_turn_read(raw_target, |read, bw| {
                            if read.tuple_arity(bw)? != 2 {
                                return None;
                            }
                            let name = read.tuple_element_1based(bw, 1)?.as_atom()?;
                            let node = read.tuple_element_1based(bw, 2)?.as_atom()?;
                            (node == kctx.dir.local_node_atom()).then_some(name)
                        })
                        .flatten()
                    {
                        name
                    } else {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    };
                    let port = if name == 0 {
                        Some(raw_target)
                    } else {
                        kctx.dir
                            .whereis_name(name)
                            .filter(|w| w.as_port().is_some())
                    };
                    let mon_ref_id = alloc_monitor_ref_id(env, kctx.dir, &opts, port);
                    let Some(port) = port else {
                        retire_fired_alias(env, &opts, mon_ref_id);
                        return Some(Ok(enqueue_named_noproc_down(
                            env,
                            kctx,
                            mon_ref_id,
                            down_tag,
                            ATOM_PORT,
                            name,
                            opts.priority,
                        )));
                    };
                    let profile = crate::trace_ops::before_port_signal(env, kctx, port);
                    if let Some(subs) = kctx.dir.subsystems() {
                        if subs.monitor_port(port, env.self_pid, mon_ref_id, name)
                            && let Some(profile) = profile
                        {
                            profile.report(env, kctx, Some(pc));
                        }
                        // Both live and already-closed ports route a `Down` signal back to
                        // `env.self_pid`, so register the outbound entry for ownership checks.
                        let origin = OriginMonitor {
                            monitor_ref: mon_ref_id,
                            target: port,
                            name,
                        };
                        add_outbound_monitor(env, origin, &opts);
                    }
                    let ref_w = alloc_local_ref_gc(env, mon_ref_id);
                    return Some(Ok(ref_w));
                }
                let kind_tag: u8 = kind
                    .as_atom()
                    .and_then(|id| {
                        env.atoms.map(|a| {
                            a.with_read_slice(|s| match s.get(id as usize).map(String::as_str) {
                                Some("socket") => 1u8,
                                Some("time_offset") => 2u8,
                                _ => 0u8,
                            })
                        })
                    })
                    .unwrap_or(0);
                if kind_tag == 1 {
                    let mon_ref_id = alloc_kernel_ref_id();
                    let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) else {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    };
                    match subs.monitor_socket(raw_target, env.self_pid, mon_ref_id, env.heap, atoms)
                    {
                        Ok(SocketMonitorAttach::Live {
                            slot_idx,
                            generation,
                        }) => {
                            let socket = pack_socket_mon_sentinel(slot_idx, generation);
                            let origin = OriginMonitor::by_id(mon_ref_id, socket);
                            add_outbound_monitor(env, origin, &opts);
                            let ref_w = alloc_local_ref_gc(env, mon_ref_id);
                            return Some(Ok(ref_w));
                        }
                        Ok(SocketMonitorAttach::AlreadyClosed { socket }) => {
                            return Some(Ok(enqueue_immediate_down(
                                env,
                                mon_ref_id,
                                down_tag,
                                atoms.intern("socket"),
                                socket,
                                kctx.dir.atom_noproc,
                                opts.priority,
                            )));
                        }
                        Err(err_a) => {
                            return Some(Err(raise_beam_error(
                                env,
                                pc,
                                *reds,
                                ATOM_ERROR,
                                RawWord::atom(err_a),
                            )));
                        }
                    }
                }
                if kind_tag == 2 {
                    // The monitor reports a change of the time offset, which only
                    // `multi_time_warp` makes; DREAM's offset never changes.
                    let is_clock_service = raw_target
                        .as_atom()
                        .and_then(|id| {
                            env.atoms.map(|a| {
                                a.with_read_slice(|s| {
                                    s.get(id as usize).map(String::as_str) == Some("clock_service")
                                })
                            })
                        })
                        .unwrap_or(false);
                    if !is_clock_service {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                    return Some(Ok(alloc_local_ref_gc(env, alloc_kernel_ref_id())));
                }
                return Some(Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badtype"),
                )));
            }
            let is_ext_pid = external_id_kind_of(env.heap, raw_target)
                == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID);
            // A pid of this node's earlier incarnation names no process (`noproc`);
            // a remote one is `noconnection` while this node is not distributed.
            let immediate_reason = if !is_ext_pid {
                None
            } else if external_names_this_node(env, kctx, raw_target) {
                Some(kctx.dir.atom_noproc)
            } else if kctx
                .dir
                .subsystems()
                .is_none_or(|subs| !subs.dist_is_alive())
            {
                env.atoms.map(|a| a.intern("noconnection"))
            } else {
                None
            };
            if let Some(reason) = immediate_reason {
                let mon_ref_id = alloc_monitor_ref_id(env, kctx.dir, &opts, None);
                retire_fired_alias(env, &opts, mon_ref_id);
                return Some(Ok(enqueue_immediate_down(
                    env,
                    mon_ref_id,
                    down_tag,
                    ATOM_PROCESS,
                    raw_target,
                    reason,
                    opts.priority,
                )));
            }
            if is_ext_pid {
                let mon_ref_id = alloc_monitor_ref_id(env, kctx.dir, &opts, Some(RawWord::NIL));
                if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                    if let Err(err_a) = subs.dist_monitor_remote(
                        env.self_pid,
                        raw_target,
                        mon_ref_id,
                        opts.tag,
                        env.heap,
                        atoms,
                    ) {
                        if let Some(cold) = env.cold_suspended.as_mut() {
                            cold.active_aliases.retain(|&r| r != mon_ref_id);
                            cold.explicit_unalias_aliases.retain(|&r| r != mon_ref_id);
                            cold.monitor_reply_demonitor
                                .retain(|&(r, _)| r != mon_ref_id);
                        }
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(err_a),
                        )));
                    }
                    add_remote_monitor(env, mon_ref_id, opts.priority);
                }
                let ref_w = alloc_local_ref_gc(env, mon_ref_id);
                return Some(Ok(ref_w));
            }
            let (resolved_pid, named_target_atom): (Option<RawWord>, u32) =
                if raw_target.as_pid().is_some() {
                    (Some(raw_target), 0)
                } else if let Some(name_atom) = raw_target.as_atom() {
                    if name_atom == ATOM_UNDEFINED {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                    (
                        kctx.dir
                            .whereis_name(name_atom)
                            .filter(|w| w.as_pid().is_some()),
                        name_atom,
                    )
                } else if let Some((name_atom, node_atom)) = env
                    .heap
                    .with_turn_read(raw_target, |read, bw| {
                        if read.tuple_arity(bw)? != 2 {
                            return None;
                        }
                        let na = read.tuple_element_1based(bw, 1)?.as_atom()?;
                        let nd = read.tuple_element_1based(bw, 2)?.as_atom()?;
                        Some((na, nd))
                    })
                    .flatten()
                {
                    if name_atom == ATOM_UNDEFINED {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                    let local_node = {
                        let cur = kctx.dir.local_node_atom();
                        if cur != 0 {
                            cur
                        } else {
                            env.atoms.map_or(0, |a| a.intern("nonode@nohost"))
                        }
                    };
                    if local_node == 0 || node_atom == local_node {
                        (
                            kctx.dir
                                .whereis_name(name_atom)
                                .filter(|w| w.as_pid().is_some()),
                            name_atom,
                        )
                    } else if let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) {
                        if !subs.dist_is_alive() {
                            return Some(Err(raise_beam_error(
                                env,
                                pc,
                                *reds,
                                ATOM_ERROR,
                                RawWord::atom(ATOM_BADARG),
                            )));
                        }
                        let mon_ref_id =
                            alloc_monitor_ref_id(env, kctx.dir, &opts, Some(RawWord::NIL));
                        if let Err(err_a) = subs.dist_monitor_remote(
                            env.self_pid,
                            raw_target,
                            mon_ref_id,
                            opts.tag,
                            env.heap,
                            atoms,
                        ) {
                            if let Some(cold) = env.cold_suspended.as_mut() {
                                cold.active_aliases.retain(|&r| r != mon_ref_id);
                                cold.explicit_unalias_aliases.retain(|&r| r != mon_ref_id);
                                cold.monitor_reply_demonitor
                                    .retain(|&(r, _)| r != mon_ref_id);
                            }
                            return Some(Err(raise_beam_error(
                                env,
                                pc,
                                *reds,
                                ATOM_ERROR,
                                RawWord::atom(err_a),
                            )));
                        }
                        add_remote_monitor(env, mon_ref_id, opts.priority);
                        let ref_w = alloc_local_ref_gc(env, mon_ref_id);
                        return Some(Ok(ref_w));
                    } else {
                        (None, name_atom)
                    }
                } else {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                };
            let mon_ref_id = alloc_monitor_ref_id(env, kctx.dir, &opts, resolved_pid);
            if let Some(target) = resolved_pid {
                if target != env.self_pid {
                    let origin = OriginMonitor {
                        monitor_ref: mon_ref_id,
                        target,
                        name: named_target_atom,
                    };
                    add_outbound_monitor(env, origin, &opts);
                    kctx.events.push(KernelTurnEvent::Monitor {
                        target,
                        monitor_ref: mon_ref_id,
                        named_target_atom,
                    });
                }
            } else {
                // Unregistered name -> immediate `{'DOWN', Ref, process, {Name, Node}, noproc}`
                retire_fired_alias(env, &opts, mon_ref_id);
                return Some(Ok(enqueue_named_noproc_down(
                    env,
                    kctx,
                    mon_ref_id,
                    down_tag,
                    ATOM_PROCESS,
                    named_target_atom,
                    opts.priority,
                )));
            }
            let ref_w = alloc_local_ref_gc(env, mon_ref_id);
            Some(Ok(ref_w))
        }
        ("demonitor", 1) | ("demonitor", 2) => {
            let mon_ref = env.regs[0];
            // Any reference of this node is accepted (`demonitor` in bif.c): a magic
            // reference, or one of an earlier incarnation, names no monitor.
            let mon_ref_id = read_local_ref_id(env.heap, mon_ref);
            if mon_ref_id.is_none() && !is_unmonitored_local_ref(env, kctx, mon_ref) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let mut opt_flush = false;
            let mut opt_info = false;
            if arity == 2 {
                let opts_w = env.regs[1];
                if !opts_w.is_nil() {
                    let fa = env.atoms.map(ClusterFastAtoms::get);
                    let max_steps =
                        (env.heap.young_top + env.heap.old_top + env.heap.lit.len()) / 2 + 1;
                    let parsed = env
                        .heap
                        .with_turn_read(opts_w, |read, _| {
                            let fa = fa?;
                            let mut cur = opts_w;
                            let mut steps = 0usize;
                            while cur.tag() == TAG_CONS {
                                if steps >= max_steps {
                                    return None;
                                }
                                steps += 1;
                                let (h, t) =
                                    read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
                                let id = h.raw().as_atom()?;
                                cur = t.raw();
                                if id == fa.o_flush {
                                    opt_flush = true;
                                } else if id == fa.o_info {
                                    opt_info = true;
                                } else {
                                    return None;
                                }
                            }
                            cur.is_nil().then_some(())
                        })
                        .flatten();
                    if parsed.is_none() {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                }
            }
            let removed_target = env.cold_suspended.as_mut().zip(mon_ref_id);
            let removed_target = removed_target.and_then(|(c, mon_ref_id)| {
                let pos = c
                    .outbound_monitors
                    .iter()
                    .position(|m| m.monitor_ref == mon_ref_id)?;
                let target = c.outbound_monitors.swap_remove(pos).target;
                if !c.prio_monitors.is_empty() {
                    c.prio_monitors.retain(|&r| r != mon_ref_id);
                }
                if !c.explicit_unalias_aliases.contains(&mon_ref_id)
                    && let Some(apos) = c.active_aliases.iter().position(|&r| r == mon_ref_id)
                {
                    c.active_aliases.swap_remove(apos);
                }
                if !c.monitor_reply_demonitor.is_empty()
                    && let Some(rpos) = c
                        .monitor_reply_demonitor
                        .iter()
                        .position(|&(r, _)| r == mon_ref_id)
                {
                    c.monitor_reply_demonitor.swap_remove(rpos);
                }
                if !c.monitor_tags.is_empty() {
                    c.monitor_tags.retain(|(r, _)| *r != mon_ref_id);
                }
                Some(target)
            });
            if let (Some(target), Some(mon_ref_id)) = (removed_target, mon_ref_id) {
                if target.as_pid().is_some() {
                    kctx.events.push(KernelTurnEvent::Demonitor {
                        target,
                        monitor_ref: mon_ref_id,
                    });
                } else if target.as_port().is_some() {
                    let profile = crate::trace_ops::before_port_signal(env, kctx, target);
                    if let Some(subs) = kctx.dir.subsystems() {
                        let _ = subs.demonitor_port(target, env.self_pid, mon_ref_id);
                    }
                    if let Some(profile) = profile {
                        profile.report(env, kctx, Some(pc));
                    }
                } else if let Some(sock_h) = unpack_socket_mon_sentinel(target) {
                    if let Some(subs) = kctx.dir.subsystems() {
                        subs.demonitor_socket(sock_h, mon_ref_id);
                    }
                } else if target == RawWord::NIL
                    && let Some(subs) = kctx.dir.subsystems()
                {
                    subs.dist_demonitor_remote(env.self_pid, mon_ref_id);
                }
            }
            // `[flush]` removes a DOWN already queued. Either way, no DOWN for this
            // monitor reaches the mailbox once `demonitor` returns: OTP converts a
            // `MONITOR_DOWN` signal only while its origin monitor is still in the
            // table (`erts_proc_sig_handle_incoming`, erl_proc_sig_queue.c), so one
            // still in flight is dropped when it folds.
            // The flush also sees what this turn sent itself (`erts_proc_sig_fetch`).
            if opt_flush && has_self_turn_events(env.self_pid, kctx.events) {
                flush_self_turn_signals(env, kctx, false);
            }
            let flushed_down = opt_flush
                && env.mailbox.unread_len(*env.msg_head) > 0
                && flush_down_in_turn_env(env, env.regs[0]);
            if !flushed_down
                && removed_target.is_some()
                && let Some(mon_ref_id) = mon_ref_id
            {
                let cold = ensure_cold_state(env.cold_suspended);
                cold.flushed_monitors.insert(mon_ref_id);
            }
            if opt_info && (flushed_down || removed_target.is_none()) {
                Some(Ok(RawWord::atom(ATOM_FALSE)))
            } else {
                Some(Ok(RawWord::atom(ATOM_TRUE)))
            }
        }
        ("alias", 0) | ("alias", 1) => {
            let mut reply_only = false;
            let mut priority = false;
            if arity == 1 {
                let opts_w = env.regs[0];
                if !opts_w.is_nil() {
                    let fa = env.atoms.map(ClusterFastAtoms::get);
                    let max_steps =
                        (env.heap.young_top + env.heap.old_top + env.heap.lit.len()) / 2 + 1;
                    let parsed = env
                        .heap
                        .with_turn_read(opts_w, |read, _| {
                            let fa = fa?;
                            let mut cur = opts_w;
                            let mut steps = 0usize;
                            while cur.tag() == TAG_CONS {
                                if steps >= max_steps {
                                    return None;
                                }
                                steps += 1;
                                let (h, t) =
                                    read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
                                let id = h.raw().as_atom()?;
                                cur = t.raw();
                                // The last of `reply` and `explicit_unalias` wins (`alias_1` in bif.c).
                                if id == fa.o_reply {
                                    reply_only = true;
                                } else if id == fa.monitor.priority {
                                    priority = true;
                                } else if id == fa.monitor.explicit_unalias {
                                    reply_only = false;
                                } else {
                                    return None;
                                }
                            }
                            cur.is_nil().then_some(())
                        })
                        .flatten();
                    if parsed.is_none() {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                }
            }
            let cold = ensure_cold_state(env.cold_suspended);
            let mut alias_id = kctx
                .dir
                .pack_local_alias_ref(env.self_pid, reply_only, priority);
            for _ in 0..65_536 {
                if !cold.active_aliases.contains(&alias_id) {
                    break;
                }
                alias_id = kctx
                    .dir
                    .pack_local_alias_ref(env.self_pid, reply_only, priority);
            }
            cold.active_aliases.push(alias_id);
            let ref_w = alloc_local_ref_gc(env, alias_id);
            Some(Ok(ref_w))
        }
        ("unalias", 1) => {
            let r0 = env.regs[0];
            if !crate::beam_ops::eval_type_test(
                env.heap,
                dreamvm_core_code::TypeTestKind::Reference,
                r0,
            ) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let was_active = read_local_ref_id(env.heap, r0)
                .and_then(|alias_id| {
                    let c = env.cold_suspended.as_mut()?;
                    let pos = c.active_aliases.iter().position(|&r| r == alias_id)?;
                    c.active_aliases.swap_remove(pos);
                    c.monitor_reply_demonitor.retain(|&(r, _)| r != alias_id);
                    c.explicit_unalias_aliases.retain(|&r| r != alias_id);
                    Some(true)
                })
                .unwrap_or(false);
            Some(Ok(bool_word(was_active)))
        }
        ("send" | "!", 2) | ("send", 3) => {
            let dst = env.regs[0];
            let msg = env.regs[1];
            let mut prio = false;
            let mut noconnect = false;
            let mut nosuspend = false;
            let fa_opt = if arity == 3 {
                env.atoms.map(ClusterFastAtoms::get)
            } else {
                None
            };
            if arity == 3 {
                let opts_w = env.regs[2];
                if !opts_w.is_nil() {
                    let max_steps =
                        (env.heap.young_top + env.heap.old_top + env.heap.lit.len()) / 2 + 1;
                    let parsed = env
                        .heap
                        .with_turn_read(opts_w, |read, _| {
                            let fa = fa_opt?;
                            let mut cur = opts_w;
                            let mut steps = 0usize;
                            while cur.tag() == TAG_CONS {
                                if steps >= max_steps {
                                    return None;
                                }
                                steps += 1;
                                let (h, t) =
                                    read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
                                let id = h.raw().as_atom()?;
                                cur = t.raw();
                                if id == fa.o_noconnect {
                                    noconnect = true;
                                } else if id == fa.o_nosuspend {
                                    nosuspend = true;
                                } else if id == fa.monitor.priority {
                                    prio = true;
                                } else {
                                    return None;
                                }
                            }
                            cur.is_nil().then_some(())
                        })
                        .flatten();
                    if parsed.is_none() {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    }
                }
            }
            match emit_beam_send_with_opts(env, Some(kctx), dst, msg, prio, noconnect, nosuspend) {
                Ok(sent) => {
                    *reds = reds.saturating_sub(sent.copy_reductions);
                    Some(Ok(if arity == 3 {
                        let a_id = match sent.status {
                            "ok" => ATOM_OK,
                            "noconnect" => fa_opt.map_or_else(
                                || env.atoms.map_or(ATOM_OK, |a| a.intern("noconnect")),
                                |fa| fa.o_noconnect,
                            ),
                            "nosuspend" => fa_opt.map_or_else(
                                || env.atoms.map_or(ATOM_OK, |a| a.intern("nosuspend")),
                                |fa| fa.o_nosuspend,
                            ),
                            other => env.atoms.map_or(ATOM_OK, |a| a.intern(other)),
                        };
                        RawWord::atom(a_id)
                    } else {
                        // A collecting send trace inside the send may have
                        // relocated the message: the collector rewrote the
                        // register window, so the result reads reg1, not the
                        // pre-call local copy.
                        env.regs[1]
                    }))
                }
                Err(ERR_PORT_BUSY_PARK) => Some(Err(Err(park_on_busy_port(env, pc, *reds)))),
                Err(atom_err) => {
                    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                        *env.pc = pc as u32;
                        *env.reductions_left = 0;
                        return Some(Err(Err(TurnOutcome::YIELD)));
                    }
                    Some(Err(raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(atom_err),
                    )))
                }
            }
        }
        ("exit", 2 | 3) | ("exit_signal", 2 | 3) => Some(eval_send_exit_signal_bif(
            env,
            kctx,
            pc,
            *reds,
            fname == "exit",
            arity,
        )),
        ("check_process_code", 2) => {
            let target_pid = env.regs[0];
            let Some(mod_atom) = env.regs[1].as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if target_pid.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if target_pid == env.self_pid {
                return Some(Ok(bool_word(self_holds_old_code(env, mod_atom))));
            }
            // Another process answers for itself: `erlang.erl` sends the system task through
            // `erts_internal:check_process_code/3` and waits for the reply.
            None
        }
        ("group_leader", 0) => {
            let explicit = env.heap.group_leader_opt();
            Some(Ok(effective_group_leader(
                explicit,
                kctx.dir,
                env.atoms,
                env.self_pid,
            )))
        }
        ("group_leader", 2) => {
            let gl_pid = env.regs[0];
            let target_pid = env.regs[1];
            let gl_ok = gl_pid.as_pid().is_some() || is_ext_pid(env.heap, gl_pid);
            if gl_ok && is_ext_pid(env.heap, target_pid) {
                // A pid on another node: `DOP_GROUP_LEADER` (`erts_internal_group_leader_2`).
                if send_remote_group_leader(env, kctx, gl_pid, target_pid) {
                    return Some(Ok(RawWord::atom(ATOM_TRUE)));
                }
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            if !gl_ok || target_pid.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            if target_pid == env.self_pid {
                env.heap.set_group_leader_raw(gl_pid);
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            // The re-run call takes the answer of the request ordered behind the update: it
            // came after the target applied the new leader, or `undefined` when the target
            // left first (`group_leader_reply` answers `badarg` for a refused signal).
            if let Some(reply) = env
                .cold_suspended
                .as_mut()
                .and_then(|c| c.process_info_reply.take())
            {
                if matches!(reply, DetachedTerm::Immediate(w) if w == RawWord::atom(ATOM_UNDEFINED))
                {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            // A target that no longer exists is `badarg` (`group_leader_2`).
            if !kctx.dir.is_alive(target_pid) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            // Another process answers after it applied the update, as the `/3` reply of
            // `erlang:group_leader/2` does: a request ordered behind the update parks this
            // call until the target has folded both.
            let det = DetachedTerm::from_owner(env.heap, gl_pid);
            kctx.events.push(KernelTurnEvent::TargetRequest {
                target: target_pid,
                signal: SignalEnvelope::SetGroupLeader { leader: det },
                dead_reply: None,
            });
            let registered_name = env.atoms.map_or(0, |a| a.intern("registered_name"));
            Some(Err(park_on_target_answer(
                env,
                kctx,
                pc,
                *reds,
                target_pid,
                DetachedTerm::immediate(RawWord::atom(registered_name)),
                2,
            )))
        }
        ("halt", 0) | ("halt", 1) | ("halt", 2) => {
            // ERTS `halt_2`: options first, then a masked non-negative status, `abort`, or a
            // crash-dump slogan (exit status 1).
            let args = &env.regs[..usize::from(arity)];
            let args: Vec<RawWord> = args.to_vec();
            let badarg = |env: &mut InterpTurnEnv<'_, '_>, cause: Option<&str>| {
                let (erlang, halt) = env
                    .atoms
                    .map_or((0, 0), |a| (a.intern("erlang"), a.intern("halt")));
                Some(Err(raise_bif_error_with_info(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    erlang,
                    halt,
                    &args,
                    Some("erl_erts_errors"),
                    cause,
                )))
            };
            let (flush, flush_timeout) = if arity == 2 {
                match halt_options(env, env.regs[1]) {
                    Some(options) => options,
                    None => return badarg(env, Some("badopt")),
                }
            } else {
                (true, None)
            };
            let halt_type = if arity == 0 {
                RawWord::small(0)
            } else {
                env.regs[0]
            };
            let status = if let Some(code) = halt_status_code(env, halt_type) {
                // A flush that cannot finish within `flush_timeout` exits 255
                // (`ERTS_HALT_FLUSH_TIMEOUT_EXIT_CODE`); a zero budget never can.
                if flush && flush_timeout == Some(0) {
                    255
                } else {
                    code
                }
            } else if halt_type == RawWord::atom(env.atoms.map_or(0, |a| a.intern("abort"))) {
                134
            } else if let Some(slogan) = halt_slogan(env, halt_type) {
                if let Some(cs) = env.code_server {
                    cs.set_halt_slogan(slogan);
                }
                1
            } else {
                return badarg(env, None);
            };
            *env.pc = pc as u32;
            *env.reductions_left = 0;
            *reds = 0;
            Some(Err(Err(TurnOutcome {
                kind: dreamvm_core_actor::TurnKind::Trap,
                payload: dreamvm_core_code::pack_halt_trap_payload(status),
            })))
        }
        ("start_timer", 3 | 4) | ("send_after", 3 | 4) => Some(eval_start_or_send_timer_bif(
            env,
            kctx,
            pc,
            *reds,
            fname == "start_timer",
            arity,
        )),
        ("cancel_timer", 1 | 2) | ("read_timer", 1 | 2) => Some(eval_cancel_or_read_timer_bif(
            env,
            kctx,
            pc,
            *reds,
            fname == "cancel_timer",
            arity,
        )),
        // `is_alive/0` is erlang.erl's `node() =/= nonode@nohost orelse
        // erts_internal:dynamic_node_name()`, which a loaded erlang.beam runs. A VM
        // without OTP's code runs no `net_kernel` to set the dynamic-name switch,
        // so only its node name decides.
        (f, ar)
            if crate::beam_ops::is_standalone_erlang_export("erlang", f, usize::from(ar))
                && !crate::trace_ops::erlang_beam_exports(env, f, ar) =>
        {
            let node = kctx.dir.local_node_atom();
            let unnamed = node == 0 || env.atoms.is_some_and(|a| a.intern("nonode@nohost") == node);
            Some(Ok(bool_word(!unnamed)))
        }
        // `setnode_2` (`dist.c`): a 32-bit creation, a node-name atom other than
        // `nonode@nohost`, a node that is not alive and a registered `net_kernel`, or
        // `badarg`. The remaining state names a node without any transport, which
        // the native distribution owner does not model, so it is refused loudly.
        ("setnode", 2) => {
            let atoms = env.atoms?;
            let (name_w, creation_w) = (env.regs[0], env.regs[1]);
            let creation_ok = creation_w
                .as_small()
                .is_some_and(|c| u32::try_from(c).is_ok());
            let name_ok = name_w.as_atom().is_some_and(|a| {
                a != atoms.intern("nonode@nohost")
                    && atoms.with_str(a, is_node_name).unwrap_or(false)
            });
            let alive = kctx.dir.subsystems().is_some_and(|s| s.dist_is_alive());
            let has_net_kernel = kctx.dir.whereis_name(atoms.intern("net_kernel")).is_some();
            let fun_atom = atoms.intern("setnode");
            if !creation_ok || !name_ok || alive || !has_net_kernel {
                return Some(Err(raise_bif_error_with_frame(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    atoms.intern("erlang"),
                    fun_atom,
                    &[name_w, creation_w],
                    Some("erl_erts_errors"),
                )));
            }
            Some(Err(raise_beam_error(
                env,
                pc,
                *reds,
                ATOM_ERROR,
                RawWord::atom(atoms.intern("notsup")),
            )))
        }
        ("nodes", 0..=2) => Some(eval_dist_nodes_bif(env, kctx, pc, *reds, arity)),
        ("disconnect_node", 1) => Some(eval_disconnect_node_bif(env, kctx, pc, *reds)),
        ("monitor_node", 2 | 3) => Some(eval_monitor_node_bif(env, kctx, pc, *reds, arity)),
        ("spawn_request_abandon", 1) => {
            let r0 = env.regs[0];
            let is_ref = crate::beam_ops::eval_type_test(
                env.heap,
                dreamvm_core_code::TypeTestKind::Reference,
                r0,
            );
            if !is_ref {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            Some(Ok(RawWord::atom(ATOM_FALSE)))
        }
        _ => {
            if let Some(pres) = try_eval_port_bif(env, kctx, pc, *reds, fname, arity, false) {
                return Some(pres);
            }
            crate::trace_ops::try_eval_trace_or_reg_bif(env, kctx, pc, reds, "erlang", fname, arity)
        }
    }
}

/// `term_to_Uint_mask` as ERTS `halt_2` reads a status: any non-negative integer, masked to
/// `INT_MAX`; the operating system then keeps its low byte.
fn halt_status_code(env: &InterpTurnEnv<'_, '_>, status: RawWord) -> Option<i32> {
    let low = if let Some(n) = status.as_small() {
        u64::try_from(n).ok()?
    } else {
        let (negative, limbs) = env
            .heap
            .with_turn_read(status, |read, bw| {
                dreamvm_core_heap::bigint::read_bigint_limbs(read, bw)
            })
            .flatten()?;
        if negative {
            return None;
        }
        *limbs.first()?
    };
    Some((low & i32::MAX as u64) as i32)
}

/// `erts_unicode_list_to_buf` as `halt_2` uses it: at most 1023 code points, anything after
/// them ignored; `None` for a non-list, a non-character element, or an earlier improper tail.
fn halt_slogan(env: &InterpTurnEnv<'_, '_>, list: RawWord) -> Option<String> {
    const HALT_MSG_SIZE: usize = 1023;
    if list.is_nil() {
        return Some(String::new());
    }
    env.heap
        .with_turn_read(list, |read, _| {
            let mut slogan = String::new();
            let mut cur = list;
            for _ in 0..HALT_MSG_SIZE {
                if cur.is_nil() {
                    return Some(slogan);
                }
                if cur.tag() != TAG_CONS {
                    return None;
                }
                let (h, t) = read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
                let code_point = u32::try_from(h.raw().as_small()?).ok()?;
                slogan.push(char::from_u32(code_point)?);
                cur = t.raw();
            }
            Some(slogan)
        })
        .flatten()
}

/// ERTS `halt_2` options: a proper list of `{flush, boolean()}` and
/// `{flush_timeout, Timeout}` with `Timeout` a non-negative integer truncated to 32 bits,
/// read as `(flush, flush_timeout)`; later entries win.
fn halt_options(env: &InterpTurnEnv<'_, '_>, opts: RawWord) -> Option<(bool, Option<u32>)> {
    let opts = unpack_proper_list(env.heap, opts)?;
    let mut options = (true, None);
    if opts.is_empty() {
        return Some(options);
    }
    let atoms = env.atoms?;
    let (flush, flush_timeout) = (atoms.intern("flush"), atoms.intern("flush_timeout"));
    for opt in opts {
        let (key, value) = env
            .heap
            .with_turn_read(opt, |read, _| {
                let tuple = BrandWord::from_raw_unchecked_brand(opt);
                if read.tuple_arity(tuple)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(tuple, 1)?.raw(),
                    read.tuple_element_1based(tuple, 2)?.raw(),
                ))
            })
            .flatten()?;
        if key == RawWord::atom(flush) && value == RawWord::atom(ATOM_TRUE) {
            options.0 = true;
        } else if key == RawWord::atom(flush) && value == RawWord::atom(ATOM_FALSE) {
            options.0 = false;
        } else if key == RawWord::atom(flush_timeout) {
            // `term_to_Uint32` on a 64-bit emulator reads a `Uint` and truncates it.
            let timeout = u64::try_from(value.as_small()?).ok()?;
            options.1 = Some(timeout as u32);
        } else {
            return None;
        }
    }
    Some(options)
}

/// Whether the running process holds the old code of `mod_atom`, scanning its running code,
/// frames and parked BEAM continuations as ERTS's `check_process_code` does.
fn self_holds_old_code(env: &InterpTurnEnv<'_, '_>, mod_atom: u32) -> bool {
    env.code_server.is_some_and(|cs| {
        cs.check_process_code(
            mod_atom,
            CodeGen::Old,
            Some(*env.active_mod_id),
            env.call_frames,
            env.catch_frames,
        ) || env.cold_suspended.as_ref().is_some_and(|cold| {
            cold.caller_frames.iter().any(|act| match act {
                dreamvm_core_actor::ParkedActivation::Beam(b) => {
                    let active_id = matches!(
                        b.call_site.completion,
                        dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                    )
                    .then_some(b.beam.active_mod_id);
                    cs.check_process_code(
                        mod_atom,
                        CodeGen::Old,
                        active_id,
                        &b.beam.call_frames,
                        &b.beam.catch_frames,
                    )
                }
                dreamvm_core_actor::ParkedActivation::Native(_) => false,
            })
        })
    })
}

fn eval_dist_nodes_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Ok(RawWord::nil());
    };
    let filter_vec = if arity >= 1 {
        if let Some(a) = env.regs[0].as_atom() {
            let valid = matches!(
                atoms.resolve(a).as_deref(),
                Some("visible" | "hidden" | "connected" | "this" | "known")
            );
            if !valid {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            }
            Some(vec![env.regs[0]])
        } else if let Some(items) = unpack_proper_list(env.heap, env.regs[0]) {
            for &it in &items {
                let valid = it.as_atom().is_some_and(|a| {
                    matches!(
                        atoms.resolve(a).as_deref(),
                        Some("visible" | "hidden" | "connected" | "this" | "known")
                    )
                });
                if !valid {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            }
            Some(items)
        } else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
    } else {
        None
    };

    let mut want_conn_id = false;
    let mut want_node_type = false;
    if arity == 2 {
        let map_w = env.regs[1];
        if !crate::beam_ops::eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Map, map_w) {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        let pairs = env
            .heap
            .with_turn_read(map_w, |read, _| {
                dreamvm_core_heap::term_cmp::collect_map_pairs(read, map_w)
            })
            .unwrap_or_default();
        for (kw, vw) in pairs {
            let (Some(ka), Some(va)) = (kw.as_atom(), vw.as_atom()) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let b = match atoms.resolve(va).as_deref() {
                Some("true") => true,
                Some("false") => false,
                _ => {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            };
            match atoms.resolve(ka).as_deref() {
                Some("connection_id") => want_conn_id = b,
                Some("node_type") => want_node_type = b,
                _ => {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            }
        }
    }

    let node_atoms = if let Some(subs) = kctx.dir.subsystems() {
        match subs.dist_nodes(filter_vec.as_deref(), atoms) {
            Ok(v) => v,
            Err(err_a) => {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(err_a),
                ));
            }
        }
    } else {
        let mut out = Vec::new();
        if let Some(ref flt) = filter_vec {
            let wants_this = flt
                .iter()
                .any(|w| w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("this"));
            let wants_known = flt
                .iter()
                .any(|w| w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("known"));
            if wants_this || wants_known {
                let local = {
                    let cur = kctx.dir.local_node_atom();
                    if cur != 0 {
                        cur
                    } else {
                        atoms.intern("nonode@nohost")
                    }
                };
                out.push(local);
            }
        }
        out
    };
    let local_node_a = {
        let cur = kctx.dir.local_node_atom();
        if cur != 0 {
            cur
        } else {
            atoms.intern("nonode@nohost")
        }
    };
    // `nodes/2` info (`dist.c` `nodes`): `this` for the local node, `visible` or
    // `hidden` with the live connection's id, and `known` with no connection for a
    // node that is only remembered.
    let subs = kctx.dir.subsystems();
    let members = |kind: &str| -> Vec<u32> {
        let kind_w = [RawWord::atom(atoms.intern(kind))];
        subs.as_ref()
            .and_then(|s| s.dist_nodes(Some(&kind_w), atoms).ok())
            .unwrap_or_default()
    };
    let (visible, hidden) = if arity == 2 && (want_conn_id || want_node_type) {
        (members("visible"), members("hidden"))
    } else {
        (Vec::new(), Vec::new())
    };
    let mut list = RawWord::nil();
    for a in node_atoms.into_iter().rev() {
        env.saved_words.push(list);
        let item_w = if arity == 2 {
            let mut kv_pairs: Vec<(RawWord, RawWord)> = Vec::with_capacity(2);
            let connected = a != local_node_a && (visible.contains(&a) || hidden.contains(&a));
            if want_conn_id {
                // The connection id is an unsigned 64-bit sequence: values past the
                // immediate range become bignums rather than `undefined`.
                let cid = connected
                    .then(|| subs.as_ref().and_then(|s| s.dist_connection_id(a, atoms)))
                    .flatten();
                let cid_val = match cid {
                    Some(id) => crate::beam_ops::alloc_u64_gc(env, id),
                    None => RawWord::atom(ATOM_UNDEFINED),
                };
                kv_pairs.push((RawWord::atom(atoms.intern("connection_id")), cid_val));
            }
            if want_node_type {
                let nt = if a == local_node_a {
                    "this"
                } else if visible.contains(&a) {
                    "visible"
                } else if hidden.contains(&a) {
                    "hidden"
                } else {
                    "known"
                };
                kv_pairs.push((
                    RawWord::atom(atoms.intern("node_type")),
                    RawWord::atom(atoms.intern(nt)),
                ));
            }
            kv_pairs.sort_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
            let alloc_from = env.heap.young_top;
            let Some((Some(map_reloc), ov)) = env.heap.with_heap_mut(|h| {
                let keys: Vec<RawWord> = kv_pairs.iter().map(|(k, _)| *k).collect();
                let vals: Vec<RawWord> = kv_pairs.iter().map(|(_, v)| *v).collect();
                let flags = dreamvm_core_heap::region::compute_flatmap_flags(&keys);
                let kt = if keys.is_empty() {
                    RawWord::EMPTY_TUPLE
                } else {
                    h.overflow_mut().alloc_tuple(&keys)
                };
                dreamvm_core_heap::flatmap::alloc_flatmap_with_descriptor_raw(h, flags, kt, &vals)
                    .ok()
            }) else {
                env.saved_words.pop();
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(atoms.intern("system_limit")),
                ));
            };
            let mut map_reloc = map_reloc;
            if let Some(ov) = ov {
                settle_overflow(env, ov, alloc_from, &mut map_reloc, 4);
            }
            alloc_tuple_gc(env, &[RawWord::atom(a), map_reloc])
        } else {
            RawWord::atom(a)
        };
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, item_w, prev);
    }
    Ok(list)
}

fn eval_disconnect_node_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(node_atom) = env.regs[0].as_atom() else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(atoms) = env.atoms else {
        return Ok(RawWord::atom(ATOM_FALSE));
    };
    if let Some(subs) = kctx.dir.subsystems() {
        match subs.dist_disconnect_node(node_atom, atoms) {
            Ok(res_a) => Ok(RawWord::atom(res_a)),
            Err(err_a) => Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(err_a),
            )),
        }
    } else {
        Ok(RawWord::atom(atoms.intern("ignored")))
    }
}

fn eval_monitor_node_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(node_atom) = env.regs[0].as_atom() else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let flag = if env.regs[1] == RawWord::atom(ATOM_TRUE) {
        true
    } else if env.regs[1] == RawWord::atom(ATOM_FALSE) {
        false
    } else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(atoms) = env.atoms else {
        return Ok(RawWord::atom(ATOM_TRUE));
    };
    let mut allow_passive_connect = false;
    if arity == 3 {
        let Some(opts) = unpack_proper_list(env.heap, env.regs[2]) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        for opt in opts {
            if opt.as_atom().and_then(|a| atoms.resolve(a)).as_deref()
                == Some("allow_passive_connect")
            {
                allow_passive_connect = true;
            } else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            }
        }
    }
    if let Some(subs) = kctx.dir.subsystems() {
        if let Err(err_a) =
            subs.dist_monitor_node_opts(env.self_pid, node_atom, flag, allow_passive_connect, atoms)
        {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(err_a),
            ));
        }
    } else {
        let notalive = atoms.intern("notalive");
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(notalive),
        ));
    }
    Ok(RawWord::atom(ATOM_TRUE))
}

pub fn try_eval_dreamvm_internal_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    mname: &str,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    match (mname, fname, arity) {
        // `dreamvm_net_kernel`'s `{connect, Type, Node}` call: `connect_node(Node, Ref)`
        // returns `ok` at once; the distribution owner answers `{Ref, true | false}`
        // once the connection attempt settles.
        ("dreamvm_internal", "connect_node", 2) => {
            let (Some(node_atom), Some(ref_id)) = (
                env.regs[0].as_atom(),
                read_local_ref_id(env.heap, env.regs[1]),
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let started = match kctx.dir.subsystems() {
                Some(subs) => subs.dist_connect_node(env.self_pid, ref_id, node_atom, atoms),
                None => Err(atoms.intern("not_supported")),
            };
            Some(match started {
                Ok(()) => Ok(RawWord::atom(ATOM_OK)),
                Err(reason) => Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(reason),
                )),
            })
        }
        // `dreamvm_net_kernel:init/1` (the `net_kernel` child of `net_sup`):
        // `start_distribution(Name, NameDomain, NetTicktimeMs, TickIntensity, Hidden,
        // DistListen, ErlEpmd, Ref)` returns `ok` at once; the distribution owner later
        // answers `{Ref, ok | {listen, Node} | {error, Reason}}`. `ErlEpmd` says the
        // registrar is OTP's `erl_epmd`, which needs an EPMD to register with.
        ("dreamvm_internal", "start_distribution", 8) => {
            let longnames = match env.regs[1].as_atom() {
                Some(a) if atoms.resolve(a).as_deref() == Some("longnames") => Some(true),
                Some(a) if atoms.resolve(a).as_deref() == Some("shortnames") => Some(false),
                _ => None,
            };
            let bool_arg = |w: RawWord| match w {
                w if w == RawWord::atom(ATOM_TRUE) => Some(true),
                w if w == RawWord::atom(ATOM_FALSE) => Some(false),
                _ => None,
            };
            let request = match (
                env.regs[0].as_atom(),
                longnames,
                env.regs[2].as_small().filter(|&ms| ms > 0),
                env.regs[3].as_small().filter(|&n| (1..=1000).contains(&n)),
                bool_arg(env.regs[4]),
                bool_arg(env.regs[5]),
                bool_arg(env.regs[6]),
                read_local_ref_id(env.heap, env.regs[7]),
            ) {
                (
                    Some(name_atom),
                    Some(longnames),
                    Some(ms),
                    Some(n),
                    Some(hidden),
                    Some(listen),
                    Some(erl_epmd),
                    Some(ref_id),
                ) => Some((
                    dreamvm_core_actor::kernel::CoreDistStartRequest {
                        name_atom,
                        longnames,
                        net_ticktime_ms: ms as u64,
                        tick_intensity: n as u32,
                        hidden,
                        listen,
                        erl_epmd,
                    },
                    ref_id,
                )),
                _ => None,
            };
            let Some((request, ref_id)) = request else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let started = match kctx.dir.subsystems() {
                Some(subs) => subs.dist_start(env.self_pid, ref_id, request, atoms),
                None => Err(atoms.intern("not_supported")),
            };
            Some(match started {
                Ok(()) => Ok(RawWord::atom(ATOM_OK)),
                Err(reason) => Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(reason),
                )),
            })
        }
        ("dreamvm_internal", "boot_script_done", 0) => {
            env.code_server?.clear_boot_in_progress();
            Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
        }
        ("dreamvm_internal", "boot_started", 0) => {
            env.code_server?.set_boot_started();
            Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
        }
        // `dreamvm_net_kernel:init/1`, between the `epmd_module`'s
        // `listen_port_please/2` and `register_node/3`: binds the pending node's
        // listener on the first free port of `First..Last` and answers
        // `{ok, Port} | {error, Reason}`, as `inet_tcp_dist:listen_loop/4` does.
        ("dreamvm_internal", "listen_distribution", 2) => {
            let port = |w: RawWord| w.as_small().and_then(|p| u16::try_from(p).ok());
            let (Some(first), Some(last)) = (port(env.regs[0]), port(env.regs[1])) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let bound = match kctx.dir.subsystems() {
                Some(subs) => subs.dist_listen(first, last, atoms),
                None => Err(atoms.intern("not_supported")),
            };
            Some(Ok(match bound {
                Ok(port) => alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_OK), RawWord::small(i64::from(port))],
                ),
                Err(reason) => {
                    alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), RawWord::atom(reason)])
                }
            }))
        }
        // `dreamvm_net_kernel:init/1` once the `epmd_module`'s `register_node/3`
        // answered `{ok, Creation}`: names the node and starts accepting, as
        // `net_kernel`'s `set_node/2` and `Mod:accept/1` do. Answers
        // `ok | {error, Reason}`.
        ("dreamvm_internal", "publish_distribution", 1) => {
            let Some(creation) = env.regs[0].as_small().and_then(|c| u32::try_from(c).ok()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let published = match kctx.dir.subsystems() {
                Some(subs) => subs.dist_publish(creation, atoms),
                None => Err(atoms.intern("not_supported")),
            };
            Some(Ok(match published {
                Ok(()) => RawWord::atom(ATOM_OK),
                Err(reason) => {
                    alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), RawWord::atom(reason)])
                }
            }))
        }
        // `dreamvm_net_kernel`'s answer to a handshake's cookie request:
        // `{cookie, Cookie}`, `invalid`, `absent`, `unavailable` or `default`.
        ("dreamvm_internal", "cookie_reply", 2) => {
            let Some(req_id) = env.regs[0].as_small().and_then(|i| u64::try_from(i).ok()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let reply_w = env.regs[1];
            let cookie_atom = env
                .heap
                .with_turn_read(reply_w, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    (read.tuple_element_1based(bw, 1)?.as_atom()? == atoms.intern("cookie"))
                        .then(|| read.tuple_element_1based(bw, 2)?.as_atom())
                        .flatten()
                })
                .flatten();
            use dreamvm_core_actor::kernel::CoreCookieReply;
            let reply = match (
                cookie_atom,
                reply_w.as_atom().and_then(|a| atoms.resolve(a)),
            ) {
                (Some(cookie), _) => {
                    CoreCookieReply::Cookie(atoms.resolve(cookie).unwrap_or_default())
                }
                (None, Some(kind)) if kind == "invalid" => CoreCookieReply::Invalid,
                (None, Some(kind)) if kind == "absent" => CoreCookieReply::Absent,
                (None, Some(kind)) if kind == "unavailable" => CoreCookieReply::Unavailable,
                (None, Some(kind)) if kind == "default" => CoreCookieReply::Default,
                _ => {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
            };
            if let Some(subs) = kctx.dir.subsystems() {
                subs.dist_cookie_reply(req_id, reply);
            }
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        // `dreamvm_net_kernel`'s answer to a dial's address request: `{ok, Ip, Port}`
        // with an IPv4 or IPv6 address tuple, or `error`.
        ("dreamvm_internal", "address_reply", 2) => {
            let Some(req_id) = env.regs[0].as_small().and_then(|i| u64::try_from(i).ok()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let reply_w = env.regs[1];
            let address = env
                .heap
                .with_turn_read(reply_w, |read, bw| {
                    if read.tuple_arity(bw)? != 3
                        || read.tuple_element_1based(bw, 1)?.raw() != RawWord::atom(ATOM_OK)
                    {
                        return None;
                    }
                    let ip_w = read.tuple_element_1based(bw, 2)?;
                    let port =
                        u16::try_from(read.tuple_element_1based(bw, 3)?.raw().as_small()?).ok()?;
                    let part = |i: usize| read.tuple_element_1based(ip_w, i)?.raw().as_small();
                    let ip = match read.tuple_arity(ip_w)? {
                        4 => {
                            let mut octets = [0u8; 4];
                            for (i, o) in octets.iter_mut().enumerate() {
                                *o = u8::try_from(part(i + 1)?).ok()?;
                            }
                            std::net::IpAddr::from(octets)
                        }
                        8 => {
                            let mut segments = [0u16; 8];
                            for (i, g) in segments.iter_mut().enumerate() {
                                *g = u16::try_from(part(i + 1)?).ok()?;
                            }
                            std::net::IpAddr::from(segments)
                        }
                        _ => return None,
                    };
                    Some(std::net::SocketAddr::new(ip, port))
                })
                .flatten();
            if address.is_none() && reply_w.as_atom() != Some(ATOM_ERROR) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            if let Some(subs) = kctx.dir.subsystems() {
                subs.dist_address_reply(req_id, address);
            }
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        // The bare `dreamvm_net_kernel`'s `init/1`: the boot node it binds and
        // registers itself, or `none`.
        ("dreamvm_internal", "boot_node", 0) => {
            let node = kctx
                .dir
                .subsystems()
                .and_then(|subs| subs.dist_take_boot_node(env.self_pid, atoms));
            Some(Ok(RawWord::atom(node.unwrap_or(atoms.intern("none")))))
        }
        ("dreamvm_internal", "stop_distribution", 0) => {
            let stopped = kctx.dir.subsystems().is_some_and(|s| s.dist_stop());
            Some(Ok(RawWord::atom(if stopped {
                ATOM_TRUE
            } else {
                ATOM_FALSE
            })))
        }
        ("dreamvm_internal", "get_net_ticktime", 0) => {
            let secs = kctx
                .dir
                .subsystems()
                .map_or(60, |s| s.dist_get_net_ticktime());
            Some(Ok(RawWord::small((secs.saturating_mul(1000)) as i64)))
        }
        ("dreamvm_internal", "set_net_ticktime", 2) => {
            let (Some(ms), Some(_tp_ms)) = (
                env.regs[0].as_small().filter(|&v| v > 0),
                env.regs[1].as_small().filter(|&v| v >= 0),
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let secs = ((ms as u64) / 1000).max(1);
            let status = kctx
                .dir
                .subsystems()
                .map_or("ignored", |s| s.dist_set_net_ticktime(secs));
            Some(Ok(RawWord::atom(atoms.intern(status))))
        }
        _ => None,
    }
}

#[inline]
/// Sends `DOP_GROUP_LEADER` for an external `target_pid`. `false` when the pid names this
/// node's own earlier incarnation (`badarg` in `erts_internal_group_leader_2`).
fn send_remote_group_leader(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    gl_pid: RawWord,
    target_pid: RawWord,
) -> bool {
    kctx.dir.subsystems().is_none_or(|subs| {
        subs.dist_group_leader_remote(env.self_pid, gl_pid, target_pid, env.heap)
            .is_ok()
    })
}

/// The group leader a process reports and logs under: its own, else the registered `user`
/// or `init`, else itself.
fn effective_group_leader(
    explicit: Option<RawWord>,
    dir: &PidSlotDirectory,
    atoms: Option<&AtomTable>,
    self_pid: RawWord,
) -> RawWord {
    explicit
        .or_else(|| {
            let atoms = atoms?;
            dir.whereis_name(atoms.intern("user"))
                .or_else(|| dir.whereis_name(atoms.intern("init")))
        })
        .unwrap_or(self_pid)
}

fn is_ext_pid(heap: &RegionOwner, w: RawWord) -> bool {
    external_id_kind_of(heap, w) == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID)
}

/// A reference this node made: a plain reference or a resource handle
/// (`is_internal_ref`).
fn is_internal_ref(heap: &RegionOwner, w: RawWord) -> bool {
    w.tag() == TAG_BOXED
        && heap
            .with_turn_read(w, |read, _| {
                let sub = read.space_slice(w.0).get(w.ptr_index())?.0 & HDR_SUBTAG_MASK;
                Some(
                    sub == dreamvm_core_word::HDR_LOCAL_REF
                        || sub == dreamvm_core_word::HDR_COLD_HANDLE,
                )
            })
            .flatten()
            .unwrap_or(false)
}

/// `erts_literal_area_collector:release_area_switch/0` and `send_copy_request/3`
/// (`beam_bif_load.c`), which only the VM's literal-area collector may call.
pub fn try_eval_literal_area_collector_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    let cs = env.code_server?;
    if !matches!(
        (fname, arity),
        ("release_area_switch", 0) | ("send_copy_request", 3)
    ) {
        return None;
    }
    let raise = |env: &mut InterpTurnEnv<'_, '_>, reason: RawWord| {
        Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, reason)))
    };
    if cs.literal_area_collector.get() != Some(&env.self_pid) {
        return raise(env, RawWord::atom(atoms.intern("notsup")));
    }
    if fname == "release_area_switch" {
        return Some(Ok(bool_word(cs.literal_pool().switch_area())));
    }
    let (target, area_id, how) = (env.regs[0], env.regs[1], env.regs[2]);
    if target.as_pid().is_none() {
        return raise(env, RawWord::atom(ATOM_BADARG));
    }
    let phase = match how.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("init") => CopyLiteralsPhase::Init,
        Some("check_gc") => CopyLiteralsPhase::CheckGc,
        Some("need_gc") => CopyLiteralsPhase::NeedGc,
        _ => return raise(env, RawWord::atom(ATOM_BADARG)),
    };
    // The request id is `{AreaId, How, Pid}`, and each reply `{copy_literals, ReqId,
    // Result}` (`erts_literal_area_collector_send_copy_request_3`, `send_cla_reply`).
    let req_id = alloc_tuple_gc(env, &[area_id, how, target]);
    env.saved_words.push(req_id);
    let reply = |env: &mut InterpTurnEnv<'_, '_>, result: &str| {
        let req_id = env.saved_words[env.saved_words.len() - 1];
        let tag = RawWord::atom(atoms.intern("copy_literals"));
        let result = RawWord::atom(atoms.intern(result));
        let tuple = alloc_tuple_gc(env, &[tag, req_id, result]);
        DetachedTerm::from_owner(env.heap, tuple)
    };
    let replies = CopyLiteralsReplies {
        ok: reply(env, "ok"),
        need_gc: reply(env, "need_gc"),
        check_gc: reply(env, "check_gc"),
    };
    env.saved_words.pop();
    let ok = replies.ok.clone();
    let area = cs.literal_pool().active_area();
    let old_block_words = area.as_ref().map_or(0, |a| a.len().max(64));
    let requester = env.self_pid;
    let sent = kctx.dir.send_signal(
        target,
        SignalEnvelope::CopyLiterals {
            requester,
            phase,
            request: Box::new(CopyLiteralsRequest {
                replies,
                area,
                old_block_words,
            }),
        },
    );
    if !sent {
        // No such process: it holds nothing, and the collector hears so at once.
        let _ = kctx.dir.send_signal(
            requester,
            SignalEnvelope::Message {
                from: requester,
                payload: ok,
            },
        );
    }
    Some(Ok(RawWord::atom(ATOM_OK)))
}

pub fn try_eval_erts_internal_spawn_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    match (fname, arity) {
        ("suspend_process", 2) => Some(Ok(eval_erts_internal_suspend_process(env, kctx, atoms))),
        ("process_display", 2) => {
            Some(Ok(eval_erts_internal_process_display(env, kctx, atoms, pc)))
        }
        ("spawn_system_process", 3) => {
            let (Some(m_atom), Some(f_atom), Some(raw_args)) = (
                env.regs[0].as_atom(),
                env.regs[1].as_atom(),
                unpack_proper_list(env.heap, env.regs[2]),
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let arity = raw_args.len();
            let mem_opts = SpawnMemOpts {
                system: true,
                ..SpawnMemOpts::default()
            };
            let code = SpawnedCode::Mfa(m_atom, f_atom, arity);
            let Some((target_sched, child_pid, slot_idx)) =
                reserve_spawn_pid(env, kctx.dir, &mem_opts, code)
            else {
                return Some(Err(raise_process_table_full(env, kctx, pc, reds)));
            };
            // The first `erts_literal_area_collector:start/0` system process is the VM's
            // literal-area collector (`erl_init.c`).
            if raw_args.is_empty()
                && atoms.resolve(m_atom).as_deref() == Some("erts_literal_area_collector")
                && atoms.resolve(f_atom).as_deref() == Some("start")
                && let Some(cs) = env.code_server
            {
                let _ = cs.literal_area_collector.set(child_pid);
            }
            let det_args = DetachedTerm::from_owner_sharing_literals(env.heap, env.regs[2]);
            let trace = spawn_trace(env, kctx.dir, false);
            note_inherited_tracers(kctx.dir, child_pid, &trace);
            if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0
                && let Some(hop) = crate::provenance::prepare_causal_hop(
                    env.cold_suspended,
                    env.self_pid,
                    child_pid,
                    kctx.dir,
                    env.timer_wheel.current_ms.saturating_mul(1_000_000),
                    "spawn_request",
                )
            {
                let _ = kctx
                    .dir
                    .send_signal(child_pid, SignalEnvelope::InitCausalToken { token: hop });
            }
            kctx.dir.shards[target_sched as usize].enqueue_spawn(PendingSpawn {
                pid: child_pid,
                slot_idx,
                target: SpawnTarget::BeamMfa {
                    mod_atom: m_atom,
                    fun_atom: f_atom,
                    args: det_args,
                    arity,
                },
                initial_link: None,
                initial_remote_link: None,
                initial_monitor: None,
                young_cap: kctx.default_young_cap,
                old_cap: kctx.default_old_cap,
                mem_opts,
                group_leader: parent_group_leader(env),
                dictionary: Vec::new(),
                trace,
                seq_token: None,
                spawn_reply: None,
            });
            Some(Ok(child_pid))
        }
        ("is_system_process", 1) => {
            let p = env.regs[0];
            // A pid of this node (`erts_internal_is_system_process_1`); one that is
            // gone, or of an earlier incarnation, is no system process.
            if external_id_kind_of(env.heap, p) == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID)
                && external_names_this_node(env, kctx, p)
            {
                return Some(Ok(RawWord::atom(ATOM_FALSE)));
            }
            if p.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let system = if p == env.self_pid {
                env.cold_suspended
                    .as_ref()
                    .is_some_and(|c| c.system_process)
            } else {
                kctx.dir.slot_for_pid(p).is_some_and(|slot| {
                    slot.proc_flags_bits.load(Ordering::Acquire)
                        & dreamvm_core_actor::PROC_FLAG_SYSTEM
                        != 0
                })
            };
            Some(Ok(bool_word(system)))
        }
        ("group_leader", 2) => {
            let gl_pid = env.regs[0];
            let target_pid = env.regs[1];
            let gl_ok = gl_pid.as_pid().is_some() || is_ext_pid(env.heap, gl_pid);
            let target_ok = target_pid.as_pid().is_some() || is_ext_pid(env.heap, target_pid);
            if !gl_ok || !target_ok {
                return Some(Ok(RawWord::atom(ATOM_BADARG)));
            }
            if target_pid == env.self_pid {
                env.heap.set_group_leader_raw(gl_pid);
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            if target_pid.as_pid().is_some() {
                // `false` is the busy answer: `erlang:group_leader/2` then asks through `/3`
                // and waits for the target's own reply.
                return Some(Ok(RawWord::atom(if kctx.dir.is_alive(target_pid) {
                    ATOM_FALSE
                } else {
                    ATOM_BADARG
                })));
            }
            if send_remote_group_leader(env, kctx, gl_pid, target_pid) {
                return Some(Ok(RawWord::atom(ATOM_TRUE)));
            }
            // This node's own earlier incarnation: `BIF_ERROR(BADARG)` in `bif.c`.
            Some(Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            )))
        }
        ("group_leader", 3) => {
            let gl_pid = env.regs[0];
            let target_pid = env.regs[1];
            let ref_w = env.regs[2];
            let gl_ok = gl_pid.as_pid().is_some() || is_ext_pid(env.heap, gl_pid);
            // `/3` acknowledges a change of a local process only, through a reference of
            // this node (`erts_internal_group_leader_3`); `/2` routes the rest.
            if !gl_ok || target_pid.as_pid().is_none() || !is_internal_ref(env.heap, ref_w) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            // The target answers once it has applied the update; a process that is gone, or
            // that refuses the signal, is answered `badarg` here.
            let status = if target_pid == env.self_pid {
                env.heap.set_group_leader_raw(gl_pid);
                ATOM_TRUE
            } else if !kctx.dir.is_alive(target_pid) {
                // Already dead before this call: deliver `{Ref, badarg}` immediately
                // into the caller's ordered mailbox so a same-turn mailbox read or
                // subsequent self-send observes it in FIFO order (OTP 29.1.2).
                ATOM_BADARG
            } else {
                // Queued behind this turn's earlier `exit/2` and sends to the same target,
                // so the request cannot overtake them; a target already gone, or one that
                // refuses it, is answered `badarg` to the requester.
                let leader = DetachedTerm::from_owner(env.heap, gl_pid);
                let tag = DetachedTerm::from_owner(env.heap, ref_w);
                kctx.events.push(KernelTurnEvent::TargetRequest {
                    target: target_pid,
                    signal: SignalEnvelope::GroupLeaderRequest {
                        leader,
                        requester: env.self_pid,
                        tag: tag.clone(),
                    },
                    dead_reply: Some((tag, ATOM_BADARG)),
                });
                return Some(Ok(RawWord::atom(ATOM_OK)));
            };
            let reply = alloc_tuple_gc(env, &[ref_w, RawWord::atom(status)]);
            env.mailbox.push_back(reply);
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        ("processes_next", 1) => {
            // The first call returns the whole live snapshot and a positive cursor; any later
            // cursor is exhausted, however many processes have exited since (init's
            // `kill_all_pids/2` kills them while iterating).
            let Some(cursor) = env.regs[0].as_small().filter(|&v| v >= 0) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let pids = kctx.dir.all_live_pids();
            if cursor > 0 || pids.is_empty() {
                return Some(Ok(RawWord::atom(atoms.intern("none"))));
            }
            let limit = pids.len() as i64;
            let mut list = RawWord::nil();
            for p in pids.into_iter().rev() {
                env.saved_words.push(list);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, p, prev);
            }
            env.saved_words.push(list);
            let list_restored = env.saved_words.pop().unwrap_or(RawWord::nil());
            Some(Ok(alloc_tuple_gc(
                env,
                &[RawWord::small(limit.max(1)), list_restored],
            )))
        }
        ("check_process_code", 1) => {
            let Some(mod_atom) = env.regs[0].as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            Some(Ok(bool_word(self_holds_old_code(env, mod_atom))))
        }
        ("request_system_task", 3 | 4) => {
            let (requester, target, prio_w, req_w) = if arity == 3 {
                (env.self_pid, env.regs[0], env.regs[1], env.regs[2])
            } else {
                (env.regs[0], env.regs[1], env.regs[2], env.regs[3])
            };
            if requester.as_pid().is_none() || target.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let prio_ok = prio_w
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .is_some_and(|s| {
                    matches!(s.as_str(), "max" | "high" | "normal" | "low" | "inherit")
                });
            if !prio_ok {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let parsed_req = env
                .heap
                .with_turn_read(req_w, |read, bw| {
                    if read.tuple_arity(bw)? != 3 {
                        return None;
                    }
                    let kind_a = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    let req_id = read.tuple_element_1based(bw, 2)?.raw();
                    let arg_a = read.tuple_element_1based(bw, 3)?.as_atom()?;
                    Some((kind_a, req_id, arg_a))
                })
                .flatten();
            let Some((kind_a, mut req_id, arg_a)) = parsed_req else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let res_bool = match atoms.resolve(kind_a).as_deref() {
                Some("garbage_collect") => {
                    let Some(major) = atoms.resolve(arg_a).and_then(|s| match s.as_str() {
                        "major" => Some(true),
                        "minor" => Some(false),
                        _ => None,
                    }) else {
                        return Some(Err(raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )));
                    };
                    if !kctx.dir.is_alive(target) {
                        false
                    } else {
                        // The target collects on its own scheduler and answers, itself
                        // included, once its earlier signals have run; one that is gone
                        // answers `false` (`noproc_res`, erl_process.c).
                        env.saved_words.push(req_id);
                        let reply_true = alloc_tuple_gc(
                            env,
                            &[
                                RawWord::atom(kind_a),
                                env.saved_words[env.saved_words.len() - 1],
                                RawWord::atom(ATOM_TRUE),
                            ],
                        );
                        let reply_true = DetachedTerm::from_owner(env.heap, reply_true);
                        let id_now = env.saved_words.pop().unwrap_or(req_id);
                        let reply_false = alloc_tuple_gc(
                            env,
                            &[RawWord::atom(kind_a), id_now, RawWord::atom(ATOM_FALSE)],
                        );
                        let reply_false = DetachedTerm::from_owner(env.heap, reply_false);
                        // In signal order behind this process's earlier signals, such as
                        // a trace change; a target that is gone answers `false`.
                        kctx.events.push(KernelTurnEvent::TargetRequest {
                            target,
                            signal: SignalEnvelope::GarbageCollect {
                                requester,
                                major,
                                reply_true,
                                reply_false,
                            },
                            dead_reply: None,
                        });
                        return Some(Ok(RawWord::atom(ATOM_OK)));
                    }
                }
                Some("check_process_code") => {
                    let old_id = env.code_server.and_then(|cs| cs.old_id_of(arg_a));
                    match old_id {
                        None => false,
                        Some(_) if target == env.self_pid => self_holds_old_code(env, arg_a),
                        Some(old_mod_id) => {
                            // Only the target's own scheduler can scan its frames: it answers
                            // with one of the two prebuilt replies.
                            env.saved_words.push(req_id);
                            let reply_true = alloc_tuple_gc(
                                env,
                                &[
                                    RawWord::atom(kind_a),
                                    env.saved_words[env.saved_words.len() - 1],
                                    RawWord::atom(ATOM_TRUE),
                                ],
                            );
                            let reply_true = DetachedTerm::from_owner(env.heap, reply_true);
                            let reply_false = alloc_tuple_gc(
                                env,
                                &[
                                    RawWord::atom(kind_a),
                                    env.saved_words[env.saved_words.len() - 1],
                                    RawWord::atom(ATOM_FALSE),
                                ],
                            );
                            let reply_false = DetachedTerm::from_owner(env.heap, reply_false);
                            req_id = env.saved_words.pop().expect("system task ID is rooted");
                            if kctx.dir.send_signal(
                                target,
                                SignalEnvelope::CheckProcessCode {
                                    requester,
                                    old_mod_id,
                                    reply_true,
                                    reply_false,
                                },
                            ) {
                                return Some(Ok(RawWord::atom(ATOM_OK)));
                            }
                            false
                        }
                    }
                }
                _ => {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
            };
            let reply = alloc_tuple_gc(env, &[RawWord::atom(kind_a), req_id, bool_word(res_bool)]);
            if requester == env.self_pid {
                env.mailbox.push_back(reply);
            } else {
                let det = DetachedTerm::from_owner(env.heap, reply);
                let _ = kctx.dir.send_signal(
                    requester,
                    SignalEnvelope::Message {
                        from: target,
                        payload: det,
                    },
                );
            }
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        ("process_flag", 3) => Some(eval_process_flag_3(env, kctx, pc, reds)),
        ("is_process_alive", 1) => {
            let p = env.regs[0];
            if p.as_pid().is_none() {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            Some(Ok(bool_word(kctx.dir.is_alive(p))))
        }
        ("is_process_alive", 2) => {
            let p = env.regs[0];
            let ref_w = env.regs[1];
            let alive = p.as_pid().is_some_and(|_| kctx.dir.is_alive(p));
            let reply = alloc_tuple_gc(env, &[ref_w, bool_word(alive)]);
            env.mailbox.push_back(reply);
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        ("time_unit" | "perf_counter_unit", 0) => Some(Ok(RawWord::small(1_000_000_000))),
        ("wait_release_literal_area_switch" | "system_check", 1) => {
            Some(Ok(RawWord::atom(ATOM_OK)))
        }
        ("set_code_and_literal_cleaner_prio", 1) => Some(Ok(RawWord::nil())),
        ("no_aux_work_threads", 0) => Some(Ok(RawWord::small(1))),
        ("gather_alloc_histograms" | "gather_carrier_info", 1) => Some(Ok(RawWord::small(0))),
        ("scheduler_wall_time", 1) => {
            let enabled = env.regs[0] == RawWord::atom(ATOM_TRUE);
            if !enabled && env.regs[0] != RawWord::atom(ATOM_FALSE) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            Some(Ok(bool_word(
                kctx.dir.set_scheduler_wall_time(env.self_pid, enabled),
            )))
        }
        ("get_dflags", 0) => {
            let tag = RawWord::atom(atoms.intern("erts_dflags"));
            Some(Ok(alloc_tuple_gc(
                env,
                &[
                    tag,
                    RawWord::small(468_283_523_004),
                    RawWord::small(17_230_663_572),
                    RawWord::small(468_283_523_004),
                    RawWord::small(8_396_866),
                    RawWord::small(8_192),
                ],
            )))
        }
        ("get_creation", 0) => {
            let creation = env
                .code_server
                .map_or(0, |cs| cs.local_vm_identity().creation);
            if creation == 0 {
                Some(Ok(RawWord::atom(ATOM_UNDEFINED)))
            } else {
                Some(Ok(RawWord::small(i64::from(creation))))
            }
        }
        // The pending half of OTP's dist-entry state machine; see
        // `dreamvm_core_bif::dist_entries`. DREAM never runs OTP's `net_kernel`,
        // so an attempt stays pending until it is aborted.
        ("new_connection", 1) => {
            let node = env.regs[0].as_atom();
            let local = match kctx.dir.local_node_atom() {
                0 => atoms.intern("nonode@nohost"),
                atom => atom,
            };
            let valid = node.is_some_and(|na| {
                na != local && atoms.with_str(na, dist_entries::is_node_name) == Some(true)
            });
            let Some(node) = node.filter(|_| valid) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let (conn_id, ref_id) = dist_entries::new_connection(atoms, node);
            let ref_w = alloc_local_ref_gc(env, ref_id);
            env.saved_words.push(ref_w);
            let handle = alloc_tuple_gc(env, &[RawWord::small(i64::from(conn_id)), ref_w]);
            let _ = env.saved_words.pop();
            Some(Ok(handle))
        }
        ("abort_pending_connection", 2) => {
            let aborted = env.regs[0]
                .as_atom()
                .zip(read_dhandle(env.heap, env.regs[1]))
                .is_some_and(|(node, (conn_id, ref_id))| {
                    dist_entries::abort_pending(atoms, node, conn_id, ref_id)
                });
            if aborted {
                // `true`: the entry was not connected, and DREAM never connects one.
                Some(Ok(RawWord::atom(ATOM_TRUE)))
            } else {
                Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )))
            }
        }
        // OTP *returns* the atom `badarg` (not an exception) unless the registered
        // `net_kernel` is the true one: the process that owns this node's dist
        // entry (`dist.c` `erts_internal_create_dist_channel_3`, `badarg:`
        // label). DREAM runs a surrogate `net_kernel` and has no Erlang dist
        // controllers, so that check never passes here.
        ("create_dist_channel", 3) => Some(Ok(RawWord::atom(ATOM_BADARG))),
        // `erts_internal:purge_module/2` (`beam_bif_load.c`): one module at a time is prepared,
        // as ERTS keeps a single `purge_state`. The code coordinator takes each step, and the
        // caller re-executes this call to read the outcome.
        ("purge_module", 2) => {
            // Only the system code purger may drive a purge (`EXC_NOTSUP` otherwise).
            if kctx.dir.whereis_name(atoms.intern("erts_code_purger")) != Some(env.self_pid) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(atoms.intern("notsup")),
                )));
            }
            let (Some(mod_a), Some(op_a), Some(cs)) = (
                env.regs[0].as_atom(),
                env.regs[1].as_atom(),
                env.code_server,
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let badarg = |env: &mut InterpTurnEnv<'_, '_>| {
                Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )))
            };
            match atoms.resolve(op_a).as_deref() {
                // A failed `on_load` image never reaches `old`: the coordinator discards it.
                Some("prepare_on_load") if cs.purge_prepared().is_none() => {
                    Some(Ok(RawWord::atom(ATOM_FALSE)))
                }
                Some(op @ ("prepare" | "abort" | "complete")) => {
                    let step = match op {
                        "prepare" => PurgeStep::Prepare,
                        "abort" => PurgeStep::Abort,
                        _ => PurgeStep::Complete,
                    };
                    let outcome = match poll_code_op(env, cs, pc, CodeOpKind::Purge) {
                        Ok(Some(outcome)) => outcome,
                        Ok(None) => {
                            let expected = (step != PurgeStep::Prepare).then_some(mod_a);
                            if cs.purge_prepared() != expected {
                                return badarg(env);
                            }
                            let receipt = stage_code_op(env, cs, CodeOpKind::Purge, mod_a, None);
                            cs.enqueue_code_op(StagedCodeOp::Purge {
                                module: mod_a,
                                receipt,
                                step,
                            });
                            return Some(Err(Err(await_code_op(env, pc, mod_a))));
                        }
                        Err(turn) => return Some(Err(Err(turn))),
                    };
                    Some(Ok(bool_word(matches!(
                        outcome,
                        CodeOpOutcome::PurgePrepared | CodeOpOutcome::Purged
                    ))))
                }
                _ => badarg(env),
            }
        }
        ("spawn_request", 4) => {
            let (Some(m_atom), Some(f_atom), Some(raw_args)) = (
                env.regs[0].as_atom(),
                env.regs[1].as_atom(),
                unpack_proper_list(env.heap, env.regs[2]),
            ) else {
                return Some(Ok(RawWord::atom(ATOM_BADARG)));
            };
            let opts_w = env.regs[3];
            let Some(opts) = parse_spawn_opts(env, kctx, opts_w, true) else {
                return Some(Ok(RawWord::atom(atoms.intern("badopt"))));
            };
            let (reply, reply_tag) = (opts.reply, opts.reply_tag);
            // A bad option is answered asynchronously, honouring `reply` and `reply_tag`.
            if opts.bad {
                let badopt = atoms.intern("badopt");
                return Some(Ok(spawn_request_error_reply(
                    env, kctx, reply, reply_tag, badopt,
                )));
            }
            let call = SpawnCall {
                code: SpawnedCode::Mfa(m_atom, f_atom, raw_args.len()),
                term: env.regs[2],
                opts,
                opts_term: Some(opts_w),
                is_request: true,
            };
            Some(Ok(match create_process(env, kctx, call) {
                Some((_, Some(ref_id))) => alloc_local_ref_gc(env, ref_id),
                _ => {
                    let system_limit = atoms.intern("system_limit");
                    let ref_w =
                        spawn_request_error_reply(env, kctx, reply, reply_tag, system_limit);
                    env.saved_words.push(ref_w);
                    crate::beam_ops::report_emulator_error(env, kctx, "Too many processes");
                    env.saved_words.pop().unwrap_or(ref_w)
                }
            }))
        }
        ("dist_spawn_request", 4) => {
            let Some(node_atom) = env.regs[0].as_atom() else {
                return Some(Ok(RawWord::atom(ATOM_BADARG)));
            };
            let mfa_parts = env
                .heap
                .with_turn_read(env.regs[1], |read, bw| {
                    if read.tuple_arity(bw)? != 3 {
                        return None;
                    }
                    let m = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    let f = read.tuple_element_1based(bw, 2)?.as_atom()?;
                    let a = read.tuple_element_1based(bw, 3)?.raw();
                    Some((m, f, a))
                })
                .flatten();
            let Some((m_atom, f_atom, args_w)) = mfa_parts else {
                return Some(Ok(RawWord::atom(ATOM_BADARG)));
            };
            let is_spawn_opt = match env.regs[3]
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .as_deref()
            {
                Some("spawn_opt") => true,
                Some("spawn_request") => false,
                _ => return Some(Ok(RawWord::atom(ATOM_BADARG))),
            };
            let gl = group_leader_word(env, kctx.dir);
            let opts_w = env.regs[2];
            let Some(subs) = kctx.dir.subsystems() else {
                return Some(Ok(RawWord::atom(ATOM_BADARG)));
            };
            let seq_trace = crate::trace_ops::prepare_seq_spawn_request(env, kctx);
            match subs.dist_spawn_request(
                env.self_pid,
                gl,
                node_atom,
                m_atom,
                f_atom,
                args_w,
                opts_w,
                is_spawn_opt,
                seq_trace,
                env.heap,
                atoms,
            ) {
                Ok((req_ref_id, mon_opt)) => {
                    if mon_opt {
                        ensure_cold_state(env.cold_suspended)
                            .outbound_monitors
                            .push(OriginMonitor::by_id(req_ref_id, RawWord::NIL));
                    }
                    let ref_w = alloc_local_ref_gc(env, req_ref_id);
                    if is_spawn_opt {
                        env.saved_words.push(ref_w);
                        let tup = alloc_tuple_gc(env, &[ref_w, bool_word(mon_opt)]);
                        let _ = env.saved_words.pop();
                        Some(Ok(tup))
                    } else {
                        Some(Ok(ref_w))
                    }
                }
                Err(err_atom) => Some(Ok(RawWord::atom(err_atom))),
            }
        }
        _ => None,
    }
}

/// Reads the options of `net_kernel:monitor_nodes/2`, or returns the `Reason` of its
/// `{error, Reason}` (`check_options/1`, `net_kernel.erl`).
fn parse_monitor_nodes_opts(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    opts: RawWord,
) -> Result<CoreMonitorNodesOpts, RawWord> {
    if opts.is_nil() || opts.tag() == TAG_CONS {
        return parse_monitor_nodes_list(env, atoms, opts);
    }
    if crate::beam_ops::eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Map, opts) {
        return parse_monitor_nodes_map(env, atoms, opts);
    }
    Err(reason_pair(env, atoms, "invalid_options", opts))
}

/// `{Name, Value}`.
fn reason_pair(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    name: &str,
    value: RawWord,
) -> RawWord {
    alloc_tuple_gc(env, &[RawWord::atom(atoms.intern(name)), value])
}

fn node_type_opt(atoms: &AtomTable, value: RawWord) -> Option<CoreNodeTypeOpt> {
    Some(match atoms.resolve(value.as_atom()?)?.as_str() {
        "visible" => CoreNodeTypeOpt::Visible,
        "hidden" => CoreNodeTypeOpt::Hidden,
        "all" => CoreNodeTypeOpt::All,
        _ => return None,
    })
}

/// The list form: `nodedown_reason`, `connection_id` and `{node_type, Type}`, which may
/// repeat with the same type.
fn parse_monitor_nodes_list(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    opts: RawWord,
) -> Result<CoreMonitorNodesOpts, RawWord> {
    let node_type_key = RawWord::atom(atoms.intern("node_type"));
    let reason_key = RawWord::atom(atoms.intern("nodedown_reason"));
    let conn_id_key = RawWord::atom(atoms.intern("connection_id"));
    let mut node_type = None;
    let mut mismatch = None;
    let mut rest = Vec::new();
    let mut tail = opts;
    let is_proper = opts.is_nil()
        || env
            .heap
            .with_turn_read(opts, |read, mut list| {
                while list.raw().tag() == TAG_CONS {
                    let (opt, tail) = read.as_cons(list)?;
                    list = tail;
                    let value = (read.tuple_arity(opt) == Some(2)
                        && read.tuple_element_1based(opt, 1)?.raw() == node_type_key)
                        .then(|| read.tuple_element_1based(opt, 2))
                        .flatten()
                        .map(|value| value.raw());
                    let opt = opt.raw();
                    match (value, node_type) {
                        (None, _) => rest.push(opt),
                        (Some(value), None) => node_type = Some((opt, value)),
                        (Some(value), Some((first, seen))) => {
                            if !dreamvm_core_heap::term_cmp::term_eq_exact(
                                read,
                                Some(atoms),
                                value,
                                seen,
                            ) {
                                mismatch = Some([opt, first]);
                                return None;
                            }
                        }
                    }
                }
                tail = list.raw();
                tail.is_nil().then_some(())
            })
            .flatten()
            .is_some();
    if let Some(opts) = mismatch {
        let opts = alloc_list(env.heap, &opts);
        return Err(reason_pair(env, atoms, "option_value_mismatch", opts));
    }
    if !is_proper {
        let found = node_type.map(|(opt, _)| opt);
        let frames = check_opt_frames(env, atoms, node_type_key, tail, found, &rest);
        let clause = reason_pair(env, atoms, "function_clause", frames);
        let exit = reason_pair(env, atoms, "EXIT", clause);
        return Err(reason_pair(env, atoms, "internal_error", exit));
    }
    let mut parsed = CoreMonitorNodesOpts::bare();
    // Taking an option out of the list reverses what is left of it.
    if let Some((opt, value)) = node_type {
        let Some(node_type) = node_type_opt(atoms, value) else {
            return Err(reason_pair(env, atoms, "bad_option_value", opt));
        };
        parsed.node_type = node_type;
        rest.reverse();
    }
    if rest.contains(&reason_key) {
        parsed.reason = true;
        rest.retain(|&opt| opt != reason_key);
        rest.reverse();
    }
    if rest.iter().all(|&opt| opt == conn_id_key) {
        parsed.conn_id = !rest.is_empty();
        return Ok(parsed);
    }
    let rest = alloc_list(env.heap, &rest);
    Err(reason_pair(env, atoms, "unknown_options", rest))
}

/// `net_kernel`'s stack when `check_opt/4` (`net_kernel.erl`) matches no clause at the
/// improper `tail` of an option list, having taken `found` and passed over `others`.
fn check_opt_frames(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    node_type_key: RawWord,
    tail: RawWord,
    found: Option<RawWord>,
    others: &[RawWord],
) -> RawWord {
    let atom = |name: &str| RawWord::atom(atoms.intern(name));
    let roots = env.saved_words.len();
    env.saved_words
        .extend([tail, found.unwrap_or(RawWord::atom(ATOM_FALSE))]);
    env.saved_words.extend_from_slice(others);
    let mut passed = RawWord::nil();
    for i in 0..others.len() {
        let opt = env.saved_words[roots + 2 + i];
        passed = alloc_cons_gc(env, opt, passed);
    }
    env.saved_words.truncate(roots + 2);
    env.saved_words.push(passed);
    if found.is_some() {
        let found = [RawWord::atom(ATOM_TRUE), env.saved_words[roots + 1]];
        env.saved_words[roots + 1] = alloc_tuple_gc(env, &found);
    }
    let mut args = RawWord::nil();
    for i in [2, 1, 0] {
        let arg = env.saved_words[roots + i];
        args = alloc_cons_gc(env, arg, args);
    }
    env.saved_words.truncate(roots);
    env.saved_words.push(args);
    let wanted = alloc_tuple_gc(env, &[node_type_key, atom("value")]);
    let args = env.saved_words.pop().unwrap_or(args);
    let args = alloc_cons_gc(env, wanted, args);

    env.saved_words.push(args);
    let mut frames = RawWord::nil();
    for (function, arity, line) in [
        ("mk_monitor_nodes_error", Some(2), 2116),
        ("check_options", Some(1), 2049),
        ("check_opt", None, 2022),
    ] {
        env.saved_words.push(frames);
        let line = alloc_tuple_gc(env, &[atom("line"), RawWord::small(line)]);
        let location = alloc_cons_gc(env, line, RawWord::nil());
        env.saved_words.push(location);
        let file = crate::beam_ops::alloc_charlist_gc(env, "net_kernel.erl");
        let file = alloc_tuple_gc(env, &[atom("file"), file]);
        let location = env.saved_words.pop().unwrap_or(location);
        let location = alloc_cons_gc(env, file, location);
        let arity = arity.map_or(env.saved_words[roots], RawWord::small);
        let frame = [atom("net_kernel"), atom(function), arity, location];
        let frame = alloc_tuple_gc(env, &frame);
        let rest = env.saved_words.pop().unwrap_or(frames);
        frames = alloc_cons_gc(env, frame, rest);
    }
    env.saved_words.truncate(roots);
    frames
}

/// The map form: `connection_id` and `nodedown_reason` with a boolean, and `node_type`.
fn parse_monitor_nodes_map(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    opts: RawWord,
) -> Result<CoreMonitorNodesOpts, RawWord> {
    let mut rest = env
        .heap
        .with_turn_read(opts, |read, _| collect_map_pairs(read, opts))
        .unwrap_or_default();
    let mut parsed = CoreMonitorNodesOpts::info_map(CoreNodeTypeOpt::None, false);
    let as_bool = |value: RawWord| match value.as_atom() {
        Some(ATOM_TRUE) => Some(true),
        Some(ATOM_FALSE) => Some(false),
        _ => None,
    };
    for name in ["connection_id", "nodedown_reason", "node_type"] {
        let key = RawWord::atom(atoms.intern(name));
        let Some(at) = rest.iter().position(|&(k, _)| k == key) else {
            continue;
        };
        let (_, value) = rest.remove(at);
        let is_valid = match name {
            "connection_id" => as_bool(value).map(|on| parsed.conn_id = on),
            "nodedown_reason" => as_bool(value).map(|on| parsed.reason = on),
            _ => node_type_opt(atoms, value).map(|node_type| parsed.node_type = node_type),
        }
        .is_some();
        if !is_valid {
            let bad = alloc_map_gc(env, atoms, &[(key, value)]);
            return Err(reason_pair(env, atoms, "bad_option_value", bad));
        }
    }
    if rest.is_empty() {
        return Ok(parsed);
    }
    let rest = alloc_map_gc(env, atoms, &rest);
    Err(reason_pair(env, atoms, "unknown_options", rest))
}

/// A map of `pairs`, whose keys are distinct.
fn alloc_map_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_with_atoms_raw;
    let alloc_from = env.heap.young_top;
    let built = env.heap.with_heap_mut(|heap| {
        alloc_flatmap_pairs_with_atoms_raw(heap, Some(atoms), pairs).unwrap_or_else(|_| {
            dreamvm_core_heap::hamt::alloc_hamt_from_pairs(heap, Some(atoms), pairs)
        })
    });
    let Some((mut map, overflow)) = built else {
        return RawWord::nil();
    };
    if let Some(overflow) = overflow {
        settle_overflow(env, overflow, alloc_from, &mut map, 0);
    }
    map
}

/// The `max_heap_size` map of `setting`, settled by [`settle_overflow`] so that a target
/// whose collections are delayed is not collected by the process answering for it.
fn alloc_max_heap_size_map_settled(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    setting: MaxHeapSize,
) -> RawWord {
    let size = i64::try_from(setting.size).unwrap_or(i64::MAX);
    let flag = |name: &str, on: bool| (RawWord::atom(atoms.intern(name)), bool_word(on));
    alloc_map_gc(
        env,
        atoms,
        &[
            flag("error_logger", setting.error_logger),
            flag("include_shared_binaries", setting.include_shared_binaries),
            flag("kill", setting.kill),
            (RawWord::atom(atoms.intern("size")), RawWord::small(size)),
        ],
    )
}

/// The part of a rendered exit reason that names the kind of crash: an atom reason is
/// whole, since each atom is its own kind (`'foo bar'` and `'foo baz'` differ), and a
/// compound reason is its leading token, so the data it carries does not split one
/// crash into many.
fn crash_reason_class(reason_summary: &str, atom_reason: bool) -> &str {
    if atom_reason {
        return reason_summary;
    }
    reason_summary
        .split(['(', ',', ' '])
        .next()
        .unwrap_or(reason_summary)
}

/// Normalized FNV-1a 64-bit crash fingerprint over `(reason class, frame spine sans lines)`.
/// Each component ends in `0xFF`, a byte no UTF-8 text contains, so neighbouring
/// components cannot run together.
fn crash_fingerprint<'a>(reason_class: &str, frames: impl Iterator<Item = &'a str>) -> u64 {
    let mut fp: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for b in bytes.iter().chain(&[0xFF]) {
            fp ^= u64::from(*b);
            fp = fp.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(reason_class.as_bytes());
    for frame in frames {
        mix(frame.as_bytes());
    }
    fp
}

/// Visits the registers, saved words and live mailbox words a boot-image capture roots.
fn visit_snapshot_roots(
    x: &mut [RawWord],
    x_ext: &mut [RawWord],
    saved_words: &mut [RawWord],
    mailbox: &mut dreamvm_core_actor::MailboxQueue,
    msg_head: u32,
    visit: &mut dyn FnMut(&mut RawWord),
) {
    x.iter_mut().for_each(&mut *visit);
    x_ext.iter_mut().for_each(&mut *visit);
    saved_words.iter_mut().for_each(&mut *visit);
    mailbox.visit_live_roots_mut(msg_head, visit);
}

/// The heap word of the first match context `actor` can still reach, found without moving
/// anything. Unreachable match contexts are garbage that a compaction drops.
fn first_live_match_context(actor: &mut Actor) -> Option<usize> {
    use dreamvm_core_word::SPACE_OLD;
    let heap = &actor.exec.heap;
    if dreamvm_core_heap::validate_no_match_ctx_in_old_slice(&heap.young[..heap.young_top]).is_ok()
        && dreamvm_core_heap::validate_no_match_ctx_in_old_slice(&heap.old[..heap.old_top]).is_ok()
    {
        return None;
    }
    let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
        return None;
    };
    let mut roots = Vec::new();
    visit_snapshot_roots(
        &mut actor.hot.x,
        &mut actor.exec.x_ext,
        &mut beam.saved_words,
        &mut actor.exec.mailbox,
        actor.hot.msg_head,
        &mut |word| roots.push(*word),
    );
    let heap = &actor.exec.heap;
    heap.push_meta_roots(&mut roots);
    let mut seen = HashSet::new();
    while let Some(word) = roots.pop() {
        if !word.is_direct_ptr() || !seen.insert(word) {
            continue;
        }
        let idx = word.ptr_index();
        let tail = match word.ptr_space() {
            SPACE_YOUNG => &heap.young[idx..heap.young_top],
            SPACE_OLD => &heap.old[idx..heap.old_top],
            _ => continue,
        };
        if word.tag() == TAG_CONS {
            roots.extend_from_slice(&tail[..2]);
            continue;
        }
        let header = tail[0].0;
        if header & HDR_SUBTAG_MASK == dreamvm_core_word::HDR_MATCH_CTX {
            return Some(idx);
        }
        let Some(layout) = dreamvm_core_heap::decode_header_layout(header) else {
            continue;
        };
        roots.extend_from_slice(&tail[layout.traced_start..layout.traced_end]);
    }
    None
}

/// Settles the spill of an allocation that began at young word `from` and overflowed the
/// young heap, keeping `root` valid. A process whose collections are delayed (one whose
/// `process_info` another process is answering) takes the spill onto its young heap
/// instead of collecting, so the caller can still rewind what it allocated.
fn settle_overflow(
    env: &mut InterpTurnEnv<'_, '_>,
    overflow: dreamvm_core_heap::OverflowScratch,
    from: usize,
    root: &mut RawWord,
    min_free: usize,
) {
    if env.cold_suspended.as_ref().is_some_and(|c| c.gc_delayed) {
        env.heap
            .absorb_overflow(overflow, from, core::slice::from_mut(root));
    } else {
        env.saved_words.push(*root);
        gc_turn_roots(env, Some(&overflow), min_free);
        *root = env.saved_words.pop().unwrap_or(*root);
    }
}

/// A binary of `bytes` on the heap, settled by [`settle_overflow`].
fn alloc_binary_settled(env: &mut InterpTurnEnv<'_, '_>, bytes: &[u8]) -> RawWord {
    let from = env.heap.young_top;
    let Some((mut bin, overflow)) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::binary::alloc_binary_raw(h, bytes))
    else {
        return RawWord::nil();
    };
    if let Some(overflow) = overflow {
        settle_overflow(env, overflow, from, &mut bin, 0);
    }
    bin
}

/// `is_node_name` (`dist.c:815`): `Name@Host` with a non-empty name of
/// `[A-Za-z0-9_-]`, a non-empty host, and exactly one `@`.
fn is_node_name(text: &str) -> bool {
    match text.split_once('@') {
        Some((name, host)) => {
            !name.is_empty()
                && !host.is_empty()
                && !host.contains('@')
                && name
                    .bytes()
                    .all(|c| c == b'-' || c == b'_' || c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

pub fn try_eval_net_kernel_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    match (fname, arity) {
        ("monitor_nodes", 1 | 2) => {
            let flag = if env.regs[0] == RawWord::atom(ATOM_TRUE) {
                true
            } else if env.regs[0] == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Some(Ok(RawWord::atom(ATOM_ERROR)));
            };
            let opts = if arity == 1 {
                CoreMonitorNodesOpts::bare()
            } else {
                match parse_monitor_nodes_opts(env, atoms, env.regs[1]) {
                    Ok(opts) => opts,
                    Err(reason) => {
                        let error = [RawWord::atom(ATOM_ERROR), reason];
                        return Some(Ok(alloc_tuple_gc(env, &error)));
                    }
                }
            };
            let refused = kctx
                .dir
                .subsystems()
                .and_then(|subs| subs.dist_monitor_nodes(env.self_pid, flag, opts).err());
            Some(Ok(match refused {
                None => RawWord::atom(ATOM_OK),
                Some(reason) => {
                    alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), RawWord::atom(reason)])
                }
            }))
        }
        ("longnames", 0) => {
            let res = match kctx.dir.subsystems().and_then(|s| s.dist_longnames()) {
                Some(b) => bool_word(b),
                None => RawWord::atom(atoms.intern("ignored")),
            };
            Some(Ok(res))
        }
        ("get_net_ticktime", 0) => {
            let secs = kctx
                .dir
                .subsystems()
                .map_or(60, |s| s.dist_get_net_ticktime());
            Some(Ok(RawWord::small(secs as i64)))
        }
        ("set_net_ticktime", 1 | 2) => {
            let Some(secs) = env.regs[0].as_small().filter(|&v| v > 0) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let status = kctx
                .dir
                .subsystems()
                .map_or("ignored", |s| s.dist_set_net_ticktime(secs as u64));
            Some(Ok(RawWord::atom(atoms.intern(status))))
        }
        _ => None,
    }
}

/// Whether `w` is an external port that names this node, an earlier or later creation of
/// it. `link/1,2` answers such a port as it answers a closed one; ports of other nodes stay
/// `badarg`.
fn external_port_names_this_node(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    w: RawWord,
) -> bool {
    if external_id_kind_of(env.heap, w) != Some(dreamvm_core_heap::etf_wire::EXT_KIND_PORT) {
        return false;
    }
    let Some(slot) = env
        .heap
        .with_turn_read(w, |read, _| {
            let hdr = read.space_slice(w.0).get(w.ptr_index())?.0;
            Some(RawWord::header_payload(hdr) as u32)
        })
        .flatten()
    else {
        return false;
    };
    let (Some(cs), Some(atoms)) = (env.code_server, env.atoms) else {
        return false;
    };
    let Some((node, _creation)) = cs.nodes.resolve(dreamvm_core_word::NodeSlot(slot)) else {
        return false;
    };
    atoms.resolve(kctx.dir.local_node_atom()).as_deref() == Some(node.as_str())
}

/// Whether this process is inside a `port_control/3` call that parked.
pub(crate) fn port_control_parked(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|c| c.port_control_wait.is_some())
}

/// The parked `port_control/3` call, once its driver has answered.
fn take_answered_port_control(env: &mut InterpTurnEnv<'_, '_>) -> Option<Box<PortControlWait>> {
    env.cold_suspended
        .as_mut()?
        .port_control_wait
        .take_if(|wait| wait.reply.is_some())
}

/// Parks the process in its `port_control/3` call at `pc`, which runs again
/// once the driver has answered.
fn park_on_port_control(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<usize, TurnOutcome> {
    *env.pc = pc as u32;
    *env.reductions_left = reds;
    Err(TurnOutcome {
        kind: dreamvm_core_actor::TurnKind::Trap,
        payload: PORT_CONTROL_WAIT_TRAP,
    })
}

/// A driver's `port_control/3` reply as a binary or a byte list.
fn port_control_reply(
    env: &mut InterpTurnEnv<'_, '_>,
    reply: &[u8],
    return_binary: bool,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    if return_binary {
        return crate::beam_ops::alloc_binary_gc(env, reply).map_err(Err);
    }
    let mut list = RawWord::nil();
    for &b in reply.iter().rev() {
        list = alloc_cons_gc(env, RawWord::small(i64::from(b)), list);
    }
    Ok(list)
}

/// The identity tables an external-format conversion needs.
fn etf_identity(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
) -> (
    Arc<dreamvm_core_word::NodeIdentityTable>,
    dreamvm_core_heap::etf_wire::VmIdentity,
) {
    match env.code_server {
        Some(cs) => {
            let mut id = cs.local_vm_identity();
            if id.node_atom_id == 0 {
                id.node_atom_id = atoms.intern(&id.node_name);
            }
            (Arc::clone(&cs.nodes), id)
        }
        None => (
            Arc::new(dreamvm_core_word::NodeIdentityTable::new()),
            dreamvm_core_heap::etf_wire::VmIdentity::new(atoms, "nonode@nohost", 0),
        ),
    }
}

/// Encodes a `port_call/3` argument term in external format.
fn port_call_encode(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
) -> Option<Vec<u8>> {
    let (nodes, local_id) = etf_identity(env, atoms);
    env.heap
        .with_turn_read(term, |read, _| {
            dreamvm_core_heap::etf_wire::encode_etf_v131(
                read,
                term,
                atoms,
                &nodes,
                &local_id,
                dreamvm_core_heap::etf_wire::EtfEncodeOpts::default(),
            )
            .ok()
        })
        .flatten()
}

/// Decodes a `port_call/3` driver reply into a term on the caller's heap.
fn port_call_decode(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    bytes: &[u8],
) -> Option<RawWord> {
    let (nodes, local_id) = etf_identity(env, atoms);
    let mut scratch = RegionOwner::with_capacity(64, 8);
    let (decoded, overflow) = scratch.with_heap_mut(|h| {
        dreamvm_core_heap::etf_wire::decode_etf_v131_to_heap(
            bytes,
            h,
            atoms,
            &nodes,
            &local_id,
            None,
            dreamvm_core_heap::etf_wire::EtfDecodeOpts::default(),
        )
    })?;
    let mut root = decoded.ok()?.root;
    if let Some(ov) = overflow {
        let mut roots = [root];
        scratch.collect_minor(&mut roots, Some(&ov));
        root = roots[0];
    }
    Some(DetachedTerm::from_owner(&mut scratch, root).materialize_into(env.heap))
}

pub fn try_eval_port_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
    is_erts_internal: bool,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let port_err = |env: &mut InterpTurnEnv<'_, 'code>, mut err_atom: u32| {
        if is_erts_internal {
            Ok(RawWord::atom(err_atom))
        } else {
            // `erts_internal` answers `badopt` for an invalid option list; the public
            // wrapper raises it as `badarg` (`badarg_with_cause/2` in `erlang.erl`).
            let mut cause = None;
            if let Some(atoms) = env.atoms
                && err_atom == atoms.intern("badopt")
            {
                err_atom = ATOM_BADARG;
                cause = Some("badopt");
            }
            // An `erlang:` port BIF fails with its own frame and `erl_erts_errors`
            // `error_info`, which `erl_erts_errors:format_error/2` turns into the
            // "argument N: not a port" message.
            let args: Vec<RawWord> = env.regs[..usize::from(arity)].to_vec();
            let (Some(erlang_atom), Some(fun_atom)) = (
                env.atoms.map(|atoms| atoms.intern("erlang")),
                env.atoms.map(|atoms| atoms.intern(fname)),
            ) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(err_atom),
                ));
            };
            Err(raise_bif_error_with_info(
                env,
                pc,
                reds,
                RawWord::atom(err_atom),
                erlang_atom,
                fun_atom,
                &args,
                Some("erl_erts_errors"),
                cause,
            ))
        }
    };

    match (fname, arity) {
        ("ports", 0) => {
            let ports = kctx
                .dir
                .subsystems()
                .map_or_else(Vec::new, |s| s.live_ports());
            let mut list = RawWord::nil();
            for p in ports.into_iter().rev() {
                env.saved_words.push(list);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, p, prev);
            }
            Some(Ok(list))
        }
        ("open_port", 2) => {
            let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let sched_home = env.self_pid.as_pid().map_or(0, |(s, _, _)| s);
            let name_w = env.regs[0];
            let opts_w = env.regs[1];
            let res = subs.open_port(
                sched_home,
                env.self_pid,
                env.heap,
                atoms,
                name_w,
                opts_w,
                &mut crate::trace_ops::port_traces(kctx),
            );
            match res {
                Ok(port_w) => {
                    if !kctx.links.contains(&port_w) {
                        kctx.links.push(port_w);
                    }
                    // The opener links to the new port, which a `procs` tracer sees.
                    crate::trace_ops::emit_proc_trace_event(env, kctx, "link", port_w);
                    Some(Ok(port_w))
                }
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_command", 2 | 3) => {
            let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            // `erts_internal_port_command_3` (erl_bif_port.c) validates in this order: the
            // option list (`badopt`), the port (`badarg`), `force` against the driver's
            // soft-busy support (`notsup`), then the iodata (`badarg`).
            let mut flags: u32 = 0;
            if arity == 3 {
                let Some(opts) = unpack_proper_list(env.heap, env.regs[2]) else {
                    return Some(port_err(env, atoms.intern("badopt")));
                };
                for opt in opts {
                    match opt.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                        Some("force") => {
                            flags |= dreamvm_core_actor::io_port_driver::PORT_CMD_FLAG_FORCE;
                        }
                        Some("nosuspend") => {
                            flags |= dreamvm_core_actor::io_port_driver::PORT_CMD_FLAG_NOSUSPEND;
                        }
                        _ => return Some(port_err(env, atoms.intern("badopt"))),
                    }
                }
            }
            let port_w = match env.regs[0].as_atom() {
                Some(a) => match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(port_err(env, ATOM_BADARG)),
                },
                None => env.regs[0],
            };
            if port_w.as_port().is_none() {
                return Some(port_err(env, ATOM_BADARG));
            }
            if flags & dreamvm_core_actor::io_port_driver::PORT_CMD_FLAG_FORCE != 0 {
                if !kctx.dir.is_alive_or_open(port_w) {
                    return Some(port_err(env, ATOM_BADARG));
                }
                if !subs.port_supports_force(port_w) {
                    return Some(port_err(env, atoms.intern("notsup")));
                }
            }
            // A busy port suspends the caller before the iodata is checked.
            let bytes = crate::beam_ops::collect_iodata_turn(env.heap, env.regs[1]);
            let profile = crate::trace_ops::before_port_signal(env, kctx, port_w);
            let res = subs.port_command(
                port_w,
                env.self_pid,
                bytes.as_deref(),
                flags,
                &mut crate::trace_ops::port_traces(kctx),
            );
            if let Some(profile) = profile
                && !matches!(
                    res,
                    Ok(PortCmdResult::BusySuspend | PortCmdResult::BusyFalse)
                )
            {
                profile.report(env, kctx, Some(pc));
            }
            match res {
                // Nothing was written: the caller waits on the port and runs the command
                // again when the port resumes it (`erts_internal_port_command_3`).
                Ok(PortCmdResult::BusySuspend) => {
                    crate::trace_ops::monitor_busy_port(kctx, env.self_pid, port_w);
                    Some(Err(Err(park_on_busy_port(env, pc, reds))))
                }
                Ok(PortCmdResult::BusyFalse) => Some(Ok(bool_word(false))),
                Ok(_) => {
                    kctx.dir
                        .statistics
                        .record_io_output(bytes.as_ref().map_or(0, Vec::len));
                    Some(Ok(bool_word(true)))
                }
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_close", 1) => {
            let Some(subs) = kctx.dir.subsystems() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let port_w = match env.regs[0].as_atom() {
                Some(a) => match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(port_err(env, ATOM_BADARG)),
                },
                None => env.regs[0],
            };
            // The caller stays linked: the port's exit signal reaches it like any
            // other linked process, as `{'EXIT', Port, normal}` when it traps exits.
            let profile = crate::trace_ops::before_port_signal(env, kctx, port_w);
            let res = subs.port_close(
                port_w,
                env.self_pid,
                false,
                &mut crate::trace_ops::port_traces(kctx),
            );
            if let Some(profile) = profile {
                profile.report(env, kctx, Some(pc));
            }
            drain_quiescent_in_turn_messages(env, kctx);
            match res {
                Ok(()) => Some(Ok(RawWord::atom(ATOM_TRUE))),
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_connect", 2) => {
            let Some(subs) = kctx.dir.subsystems() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let port_w = match env.regs[0].as_atom() {
                Some(a) => match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(port_err(env, ATOM_BADARG)),
                },
                None => env.regs[0],
            };
            let profile = crate::trace_ops::before_port_signal(env, kctx, port_w);
            let res = subs.port_connect(
                port_w,
                env.self_pid,
                env.regs[1],
                false,
                &mut crate::trace_ops::port_traces(kctx),
            );
            if let Some(profile) = profile {
                profile.report(env, kctx, Some(pc));
            }
            drain_quiescent_in_turn_messages(env, kctx);
            match res {
                Ok(()) => Some(Ok(RawWord::atom(ATOM_TRUE))),
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_control", 3) => {
            let Some(subs) = kctx.dir.subsystems() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            if port_control_parked(env) {
                let Some(wait) = take_answered_port_control(env) else {
                    return Some(Err(park_on_port_control(env, pc, reds)));
                };
                let Some(reply) = wait.reply else {
                    return Some(port_err(env, ATOM_BADARG));
                };
                let mut sink = crate::trace_ops::port_traces(kctx);
                for trace in reply.traces {
                    sink.port_trace(trace);
                }
                let profile = wait.profile;
                let profile = profile.and_then(|p| PortCallProfile::resume(kctx, p));
                if let Some(profile) = profile {
                    profile.report(env, kctx, Some(pc));
                }
                drain_quiescent_in_turn_messages(env, kctx);
                return Some(match reply.outcome {
                    Ok(reply) => port_control_reply(env, &reply, wait.ticket.return_binary),
                    Err(err_a) => port_err(env, err_a),
                });
            }
            let port_w = match env.regs[0].as_atom() {
                Some(a) => match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(port_err(env, ATOM_BADARG)),
                },
                None => env.regs[0],
            };
            let Some(cmd_i) = env.regs[1].as_small() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let Ok(cmd) = u32::try_from(cmd_i) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let Some(bytes) = crate::beam_ops::collect_iodata_turn(env.heap, env.regs[2]) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let profile = crate::trace_ops::before_port_signal(env, kctx, port_w);
            // A deferred reply is traced from another thread, maybe before this
            // turn ends.
            deliver_queued_process_traces(env, kctx);
            let res = subs.port_control_start(
                port_w,
                env.self_pid,
                cmd,
                &bytes,
                &mut crate::trace_ops::port_traces(kctx),
            );
            if let Ok(PortControlStart::Parked(ticket)) = res {
                ensure_cold_state(env.cold_suspended).port_control_wait =
                    Some(Box::new(PortControlWait {
                        ticket,
                        // The call reports its profile once it has run.
                        profile: profile.map(PortCallProfile::park),
                        reply: None,
                    }));
                return Some(Err(park_on_port_control(env, pc, reds)));
            }
            if let Some(profile) = profile {
                profile.report(env, kctx, Some(pc));
            }
            drain_quiescent_in_turn_messages(env, kctx);
            match res {
                Ok(PortControlStart::Ready {
                    reply,
                    return_binary,
                }) => Some(port_control_reply(env, &reply, return_binary)),
                Ok(PortControlStart::Parked(_)) => Some(port_err(env, ATOM_BADARG)),
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_call", 3) => {
            let (Some(subs), Some(atoms_for_call)) = (kctx.dir.subsystems(), env.atoms) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let port_w = match env.regs[0].as_atom() {
                Some(a) => match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(port_err(env, ATOM_BADARG)),
                },
                None => env.regs[0],
            };
            let Some(cmd_i) = env.regs[1].as_small() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let Ok(cmd) = u32::try_from(cmd_i) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            // `erts_internal:port_call/3` hands the driver the term in external format and
            // decodes its reply the same way (`io.c`), so any term is a valid argument.
            let Some(bytes) = port_call_encode(env, atoms_for_call, env.regs[2]) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let profile = crate::trace_ops::before_port_signal(env, kctx, port_w);
            let res = subs.port_call(port_w, cmd, &bytes);
            if let Some(profile) = profile {
                profile.report(env, kctx, Some(pc));
            }
            drain_quiescent_in_turn_messages(env, kctx);
            match res {
                Ok(out_bytes) => {
                    let Some(term) = port_call_decode(env, atoms_for_call, &out_bytes) else {
                        return Some(port_err(env, ATOM_BADARG));
                    };
                    if is_erts_internal {
                        // The internal BIF answers `{ok, Term}`; the public wrapper unwraps it.
                        env.saved_words.push(term);
                        let ok = alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), term]);
                        env.saved_words.pop();
                        Some(Ok(ok))
                    } else {
                        Some(Ok(term))
                    }
                }
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        ("port_get_data", 1) | ("port_set_data", 2) => {
            // Both accept a port or the name a port is registered under.
            let Some(subs) = kctx.dir.subsystems() else {
                return Some(port_err(env, ATOM_BADARG));
            };
            let port_w = match env.regs[0].as_atom() {
                Some(a) => kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()),
                None => env.regs[0].as_port().map(|_| env.regs[0]),
            };
            let Some(port_w) = port_w else {
                return Some(port_err(env, ATOM_BADARG));
            };
            if arity == 2 {
                let data = DetachedTerm::from_owner(env.heap, env.regs[1]);
                match subs.port_set_data(port_w, data) {
                    Ok(()) => Some(Ok(RawWord::atom(ATOM_TRUE))),
                    Err(err_a) => Some(port_err(env, err_a)),
                }
            } else {
                match subs.port_get_data(port_w, env.heap) {
                    Ok(val) => Some(Ok(val)),
                    Err(err_a) => Some(port_err(env, err_a)),
                }
            }
        }
        ("port_info", 1 | 2) => {
            let (Some(subs), Some(atoms)) = (kctx.dir.subsystems(), env.atoms) else {
                return Some(port_err(env, ATOM_BADARG));
            };
            // `erts_internal_port_info_1/2` (erl_bif_port.c): the target is classified before
            // the item. A registered name or port that no longer exists is `undefined`; any
            // other term is `badtype` for the two-argument form and `badarg` for the
            // one-argument form.
            let port_w = if let Some(a) = env.regs[0].as_atom() {
                match kctx.dir.whereis_name(a).filter(|w| w.as_port().is_some()) {
                    Some(p) => p,
                    None => return Some(Ok(RawWord::atom(ATOM_UNDEFINED))),
                }
            } else if env.regs[0].as_port().is_some() {
                if !kctx.dir.is_alive_or_open(env.regs[0]) {
                    return Some(Ok(RawWord::atom(ATOM_UNDEFINED)));
                }
                env.regs[0]
            } else if arity == 2 && is_erts_internal {
                return Some(port_err(env, atoms.intern("badtype")));
            } else {
                return Some(port_err(env, ATOM_BADARG));
            };
            // The port answers an info request in line whatever the item, a bad
            // one included (`erts_port_info`).
            if let Some(profile) = crate::trace_ops::before_port_signal(env, kctx, port_w) {
                profile.report(env, kctx, Some(pc));
            }
            let item_opt = if arity == 2 {
                let Some(a) = env.regs[1].as_atom() else {
                    return Some(port_err(env, ATOM_BADARG));
                };
                Some(a)
            } else {
                None
            };
            match subs.port_info(port_w, item_opt, env.heap, atoms) {
                Ok(val) => Some(Ok(val)),
                Err(err_a) => Some(port_err(env, err_a)),
            }
        }
        _ => None,
    }
}

#[inline]
fn drain_quiescent_in_turn_messages(env: &mut InterpTurnEnv<'_, '_>, kctx: &KernelTurnCtx<'_>) {
    if !kctx.events.is_empty()
        || *kctx.gates != 0
        || dreamvm_core_heap::quota::has_active_isolate_quota()
        || env
            .cold_suspended
            .as_deref()
            .is_some_and(|c| !c.call_waits.is_empty())
    {
        return;
    }
    let Some(slot) = kctx.dir.slot_for_pid(env.self_pid) else {
        return;
    };
    let Some(msgs) = slot.try_drain_messages_only() else {
        return;
    };
    let preserve_seq = kctx.dir.seq_tokens_used();
    let preserve_causal = (*kctx.gates & dreamvm_core_actor::gate_bits::SEQ_CAUSAL) != 0
        || env.mailbox.has_causal_tokens();
    for (from, payload) in msgs {
        let msg_w = env.materialize_message(payload);
        if from.is_nil() || from.as_port().is_some() {
            env.mailbox
                .push_back_preserving_ext(msg_w, preserve_seq, preserve_causal);
        } else {
            env.mailbox.push_back(msg_w);
        }
    }
}

/// The last millisecond of OTP's internal monotonic clock on a 64-bit build with
/// a nanosecond time unit (`ERTS_MONOTONIC_END` in `erl_time.h`).
const MONOTONIC_END_MS: i64 = 9_223_372_036_000;
/// The internal monotonic clock starts one time unit, one second, past zero
/// (`ERTS_MONOTONIC_BEGIN`), so that much of its range is already spent.
const MONOTONIC_BEGIN_MS: i64 = 1_000;
/// The milliseconds a timer may reach past `start_time`, which `end_time` also reports.
pub(crate) const MONOTONIC_SPAN_MS: i64 = MONOTONIC_END_MS - MONOTONIC_BEGIN_MS;

fn eval_start_or_send_timer_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    wrap_timeout_tuple: bool,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let time_w = env.regs[0];
    let dest_w = env.regs[1];
    let msg_w = env.regs[2];
    // `send_after_3,4` / `start_timer_3,4` (`erl_hl_timer.c`): options fail with cause
    // `badopt`, the time with cause `time`, and the destination with a plain BIF badarg.
    let fail = |env: &mut InterpTurnEnv<'_, 'code>, cause: Option<&str>| {
        let args = [env.regs[0], env.regs[1], env.regs[2], env.regs[3]];
        let erl_a = env.atoms.map_or(0, |a| a.intern("erlang"));
        let fun_a = env.atoms.map_or(0, |a| {
            a.intern(if wrap_timeout_tuple {
                "start_timer"
            } else {
                "send_after"
            })
        });
        Err(raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            fun_a,
            &args[..arity as usize],
            Some("erl_erts_errors"),
            cause,
        ))
    };
    let mut abs = false;
    if arity == 4 {
        let Some(parsed) = parse_bif_timer_abs(env, env.regs[3]) else {
            return fail(env, Some("badopt"));
        };
        abs = parsed;
    }
    let Some(raw_time) = time_w.as_small() else {
        return fail(env, Some("time"));
    };
    // `parse_timeout_pos`: a time must fall inside the monotonic clock's range,
    // unlike a `receive ... after`, which stops at 32 bits. The timer clock counts
    // from the VM's start, where Erlang monotonic time is `start_time` and OTP's
    // internal clock stands at `ERTS_MONOTONIC_BEGIN`. An absolute time is Erlang
    // monotonic milliseconds, so it maps to the timer clock less `start_time` and
    // must land in `0 ..= END - BEGIN`; a relative one also spends the time
    // already elapsed.
    let span_ms = MONOTONIC_SPAN_MS;
    let now_ms = i64::try_from(kctx.dir.current_clock_ms()).unwrap_or(i64::MAX);
    let start_ms = dreamvm_core_heap::clock::MONOTONIC_START_NS / 1_000_000;
    let (clock_ms, max_ms) = if abs {
        (raw_time.saturating_sub(start_ms), span_ms)
    } else {
        (raw_time, span_ms - now_ms)
    };
    if !(0..=max_ms).contains(&clock_ms) {
        return fail(env, Some("time"));
    }
    if dest_w.as_pid().is_none() && dest_w.as_atom().is_none() {
        return fail(env, None);
    }
    let delay_ms = clock_ms as u64;
    let ref_id = dreamvm_core_word::alloc_ref_id();

    env.saved_words.push(dest_w);
    env.saved_words.push(msg_w);
    if env.heap.young_top + 2 > env.heap.young.len() {
        gc_turn_roots(env, None, 2);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::local_ref_header();
    env.heap.young[top + 1] = RawWord(ref_id);
    env.heap.young_top = top + 2;
    let tref = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);

    let msg_reloc = env.saved_words.pop().unwrap_or(msg_w);
    let dest_reloc = env.saved_words.pop().unwrap_or(dest_w);

    env.saved_words.push(tref);
    env.saved_words.push(dest_reloc);
    let payload_w = if wrap_timeout_tuple {
        alloc_tuple_gc(env, &[RawWord::atom(ATOM_TIMEOUT), tref, msg_reloc])
    } else {
        msg_reloc
    };
    let dest_final = env.saved_words.pop().unwrap_or(dest_reloc);
    let tref_final = env.saved_words.pop().unwrap_or(tref);
    let payload_det = DetachedTerm::from_owner(env.heap, payload_w);

    kctx.dir
        .schedule_bif_timer(ref_id, delay_ms, abs, dest_final, payload_det);
    let now_ms = kctx.dir.current_clock_ms();
    let due_ms = if abs {
        delay_ms
    } else {
        now_ms.saturating_add(delay_ms)
    };
    if due_ms <= now_ms {
        let _ = kctx.dir.advance_bif_timers_to(now_ms);
    }
    Ok(tref_final)
}

fn eval_cancel_or_read_timer_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    is_cancel: bool,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let tref = env.regs[0];
    if !crate::beam_ops::eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Reference, tref)
    {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }
    let mut is_async = false;
    let mut want_info = true;
    if arity == 2 {
        let Some(opts) = crate::beam_ops::unpack_proper_list(env.heap, env.regs[1]) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        let Some(atoms) = env.atoms else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        for opt in opts {
            let kv = env
                .heap
                .with_turn_read(opt, |r, bw| {
                    if r.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    Some((
                        r.tuple_element_1based(bw, 1)?.raw(),
                        r.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten();
            let Some((kw, vw)) = kv else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let Some(ka) = kw.as_atom().and_then(|a| atoms.resolve(a)) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let b = if vw == RawWord::atom(ATOM_TRUE) {
                true
            } else if vw == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            match ka.as_str() {
                "async" => is_async = b,
                "info" if is_cancel => want_info = b,
                _ => {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            }
        }
    }

    let rem_opt = read_local_ref_id(env.heap, tref).and_then(|id| {
        if is_cancel {
            kctx.dir.cancel_bif_timer(id)
        } else {
            kctx.dir.read_bif_timer(id)
        }
    });
    let res_w = match rem_opt {
        Some(rem) => RawWord::small(i64::try_from(rem).unwrap_or(i64::MAX >> 4)),
        None => RawWord::atom(ATOM_FALSE),
    };

    if arity == 2 {
        if !want_info {
            return Ok(RawWord::atom(ATOM_OK));
        }
        if is_async {
            if let Some(atoms) = env.atoms {
                let tag = RawWord::atom(atoms.intern(if is_cancel {
                    "cancel_timer"
                } else {
                    "read_timer"
                }));
                let msg = alloc_tuple_gc(env, &[tag, tref, res_w]);
                let det = DetachedTerm::from_owner(env.heap, msg);
                let _ = kctx.dir.send_signal(
                    env.self_pid,
                    SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload: det,
                    },
                );
            }
            return Ok(RawWord::atom(ATOM_OK));
        }
    }
    Ok(res_w)
}

/// Parses a `max_heap_size` value like `erts_max_heap_size` (`erl_gc.c`): an
/// integer size, or a map whose mandatory `size` is joined by optional boolean
/// `kill`, `error_logger`, and `include_shared_binaries` overrides of `base`.
/// Other map keys are ignored.
pub(crate) fn parse_max_heap_opt(
    env: &InterpTurnEnv<'_, '_>,
    val_w: RawWord,
    base: MaxHeapSize,
) -> Option<MaxHeapSize> {
    if let Some(sz) = val_w.as_small() {
        return u64::try_from(sz)
            .ok()
            .map(|size| MaxHeapSize { size, ..base });
    }
    let atoms = env.atoms?;
    env.heap
        .with_turn_read(val_w, |read, _| {
            // A non-map reads as no pairs and fails the mandatory `size`.
            let mut size = None;
            let mut setting = base;
            for (k, v) in collect_map_pairs(read, val_w) {
                let Some(key) = k.as_atom().and_then(|a| atoms.resolve(a)) else {
                    continue;
                };
                let flag = match key.as_str() {
                    "size" => {
                        size = Some(v.as_small().and_then(|n| u64::try_from(n).ok())?);
                        continue;
                    }
                    "kill" => &mut setting.kill,
                    "error_logger" => &mut setting.error_logger,
                    "include_shared_binaries" => &mut setting.include_shared_binaries,
                    _ => continue,
                };
                *flag = match v {
                    w if w == RawWord::atom(ATOM_TRUE) => true,
                    w if w == RawWord::atom(ATOM_FALSE) => false,
                    _ => return None,
                };
            }
            Some(MaxHeapSize {
                size: size?,
                ..setting
            })
        })
        .flatten()
}

/// A spawn's options as `erts_parse_spawn_opts` (`erl_process.c`) reads them.
struct SpawnOpts {
    /// Whether the spawn links, `Some(true)` with a priority link.
    link: Option<bool>,
    monitor: Option<MonitorOpts>,
    /// Which outcomes of a `spawn_request` are reported.
    reply: SpawnReplyMode,
    /// `{reply_tag, Tag}`, on the caller's heap.
    reply_tag: Option<RawWord>,
    mem: SpawnMemOpts,
    young_cap: usize,
    /// One of the options is bad. The others are read all the same.
    bad: bool,
}

impl SpawnOpts {
    fn new(young_cap: usize) -> Self {
        Self {
            link: None,
            monitor: None,
            reply: SpawnReplyMode::Yes,
            reply_tag: None,
            mem: SpawnMemOpts::default(),
            young_cap,
            bad: false,
        }
    }
}

/// Reads a spawn's option list, or returns `None` when it is not a proper list. Only a
/// `spawn_request` takes `reply` and `reply_tag`.
fn parse_spawn_opts(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    opts_w: RawWord,
    is_request: bool,
) -> Option<SpawnOpts> {
    let list = unpack_proper_list(env.heap, opts_w)?;
    let atoms = env.atoms?;
    let mut opts = SpawnOpts::new(kctx.default_young_cap);
    let mut min_heap = crate::beam_ops::system_min_heap_size(env);
    for opt in list {
        let is_valid = if let Some(name) = opt.as_atom() {
            match atoms.resolve(name).as_deref() {
                Some("link") => {
                    opts.link.get_or_insert(false);
                    true
                }
                Some("monitor") => {
                    opts.monitor = Some(MonitorOpts::default());
                    true
                }
                _ => false,
            }
        } else {
            parse_spawn_opt_pair(env, kctx, atoms, opt, is_request, &mut opts, &mut min_heap)
                .is_some()
        };
        opts.bad |= !is_valid;
    }
    let max_heap = opts
        .mem
        .max_heap
        .unwrap_or_else(|| crate::beam_ops::system_max_heap_size(env));
    opts.bad |= !max_heap_fits_min_heap(max_heap, min_heap);
    Some(opts)
}

/// Reads one `{Name, Value}` option, or returns `None` for a bad one.
fn parse_spawn_opt_pair(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    atoms: &AtomTable,
    opt: RawWord,
    is_request: bool,
    opts: &mut SpawnOpts,
    min_heap: &mut usize,
) -> Option<()> {
    let (name, value) = env
        .heap
        .with_turn_read(opt, |read, bw| {
            if read.tuple_arity(bw)? != 2 {
                return None;
            }
            Some((
                read.tuple_element_1based(bw, 1)?.as_atom()?,
                read.tuple_element_1based(bw, 2)?.raw(),
            ))
        })
        .flatten()?;
    let value_name = || atoms.resolve(value.as_atom()?);
    match atoms.resolve(name)?.as_str() {
        "link" => opts.link = Some(parse_priority_opts(env, value)?),
        "monitor" => {
            let names = ClusterFastAtoms::get(atoms).monitor;
            opts.monitor = Some(parse_monitor_opts(env.heap, &names, value)?);
        }
        "reply" if is_request => opts.reply = SpawnReplyMode::from_name(&value_name()?)?,
        "reply_tag" if is_request => opts.reply_tag = Some(value),
        "priority" => {
            opts.mem.priority = dreamvm_core_actor::ProcessPriority::from_name(&value_name()?)?;
        }
        "async_dist" => {
            opts.mem.async_dist = match value {
                w if w == RawWord::atom(ATOM_TRUE) => true,
                w if w == RawWord::atom(ATOM_FALSE) => false,
                _ => return None,
            };
        }
        "message_queue_data" => {
            opts.mem.off_heap_message_queue = parse_message_queue_data(atoms, value)?;
        }
        "min_heap_size" => {
            let words = value.as_small().filter(|&n| n >= 0)? as usize;
            opts.young_cap = next_otp_heap_size(words);
            *min_heap = spawn_min_heap_size(crate::beam_ops::system_min_heap_size(env), words);
            opts.mem.min_heap_size = *min_heap as u64;
        }
        "max_heap_size" => {
            let base = crate::beam_ops::system_max_heap_size(env);
            opts.mem.max_heap = Some(parse_max_heap_opt(env, value, base)?);
        }
        "min_bin_vheap_size" => {
            opts.mem.min_bin_vheap_size = value.as_small().filter(|&n| n >= 0)? as u64;
        }
        "fullsweep_after" => {
            opts.mem.fullsweep_after = Some(parse_spawn_fullsweep_after(value)?);
        }
        "scheduler" => {
            opts.mem.bound_scheduler = parse_bound_scheduler(value, kctx.dir.num_schedulers())?;
        }
        _ => return None,
    }
    Some(())
}

/// Reads a nonnegative small integer, saturating at the process setting's limit.
fn parse_spawn_fullsweep_after(value: RawWord) -> Option<u32> {
    let n = value.as_small().filter(|&n| n >= 0)?;
    Some(u32::try_from(n).unwrap_or(u32::MAX))
}

/// A spawn's `min_heap_size` option as `erts_parse_spawn_opts` (`erl_process.c`)
/// records it: at least the system minimum, else the next heap size.
fn spawn_min_heap_size(system_min: usize, words: usize) -> usize {
    if words < system_min {
        system_min
    } else {
        next_otp_heap_size(words)
    }
}

/// `erts_parse_spawn_opts` rejects a nonzero `max_heap_size`, the system's unless the
/// spawn has its own, below the new process's `min_heap_size`.
fn max_heap_fits_min_heap(max_heap: MaxHeapSize, min_heap: usize) -> bool {
    max_heap.size == 0 || max_heap.size >= min_heap as u64
}

/// Answers inbound spawn requests from the system settings of the code server in `cell`.
fn install_spawn_heap_resolver(dir: &PidSlotDirectory, cell: &Arc<RwLock<Arc<CodeServer>>>) {
    let cell = Arc::downgrade(cell);
    dir.set_spawn_heap_resolver(Box::new(move |request| {
        let cell = cell.upgrade()?;
        let cs = Arc::clone(&cell.read().unwrap_or_else(|e| e.into_inner()));
        let system_min = cs.min_heap_size.load(Ordering::Acquire);
        let words = request
            .min_heap_size
            .map(|words| usize::try_from(words).unwrap_or(usize::MAX));
        let min_heap = words.map(|words| spawn_min_heap_size(system_min, words));
        let system_max = cs.system_max_heap_size();
        let max_heap = request
            .max_heap
            .map_or(system_max, |max| max.resolve(system_max));
        max_heap_fits_min_heap(max_heap, min_heap.unwrap_or(system_min)).then(|| SpawnHeap {
            young_cap: next_otp_heap_size(words.unwrap_or(0)),
            min_heap_size: min_heap.unwrap_or(0) as u64,
            max_heap,
        })
    }));
}

/// `process_info(_, garbage_collection)`: `{max_heap_size, Map}` followed by the
/// integer `entries`, in `erl_bif_info.c`'s order.
fn gc_settings_list(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    max_heap: MaxHeapSize,
    entries: &[(u32, i64)],
) -> RawWord {
    let mut list = RawWord::nil();
    for &(ka, v) in entries.iter().rev() {
        env.saved_words.push(list);
        let t = alloc_tuple_gc(env, &[RawWord::atom(ka), RawWord::small(v)]);
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, t, prev);
    }
    env.saved_words.push(list);
    let map = alloc_max_heap_size_map_settled(env, atoms, max_heap);
    let t = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("max_heap_size")), map]);
    let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
    alloc_cons_gc(env, t, prev)
}

/// The `message_queue_data` mode atom.
fn message_queue_data_atom(atoms: &AtomTable, off_heap: bool) -> RawWord {
    RawWord::atom(atoms.intern(if off_heap { "off_heap" } else { "on_heap" }))
}

/// `message_queue_data` accepts `on_heap` and `off_heap`; `Some(true)` is `off_heap`.
fn parse_message_queue_data(atoms: &AtomTable, value: RawWord) -> Option<bool> {
    match atoms.resolve(value.as_atom()?)?.as_str() {
        "off_heap" => Some(true),
        "on_heap" => Some(false),
        _ => None,
    }
}

/// `{scheduler, N}` as `erts_parse_spawn_opts` (`erl_process.c`) accepts it: a small
/// integer from 0 (unbound) to the number of schedulers.
fn parse_bound_scheduler(value: RawWord, schedulers: usize) -> Option<u16> {
    let n = value.as_small()?;
    (0..=schedulers as i64).contains(&n).then_some(n as u16)
}

/// Reserves the pid of a new process: on its bound scheduler, or round robin. Whoever
/// sees the pid from then on reads the process's settings with it.
#[inline]
fn reserve_spawn_pid(
    env: &InterpTurnEnv<'_, '_>,
    dir: &PidSlotDirectory,
    mem_opts: &SpawnMemOpts,
    code: SpawnedCode,
) -> Option<(u16, RawWord, u32)> {
    let new = NewProcess {
        parent: env.self_pid.as_pid().map(|_| env.self_pid),
        initial_call: match code {
            SpawnedCode::Mfa(m, f, arity) => u8::try_from(arity).ok().map(|arity| (m, f, arity)),
            SpawnedCode::Fun => None,
        },
        max_heap: mem_opts
            .max_heap
            .unwrap_or_else(|| crate::beam_ops::system_max_heap_size(env)),
        off_heap_message_queue: mem_opts.off_heap_message_queue,
    };
    dir.try_reserve_pid(mem_opts.bound_scheduler.checked_sub(1), &new)
}

/// The reference `spawn_request` returns for a request that fails before a process
/// exists, delivering `{Tag, Ref, error, Reason}` unless `reply` suppresses errors
/// (`erts_send_local_spawn_reply`, `erl_process.c`).
fn spawn_request_error_reply(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    reply: SpawnReplyMode,
    reply_tag: Option<RawWord>,
    reason_atom: u32,
) -> RawWord {
    let tag = reply_tag.unwrap_or_else(|| spawn_reply_atom(env));
    env.saved_words.push(tag);
    let ref_w = alloc_local_ref_gc(env, alloc_kernel_ref_id());
    let tag = env.saved_words.pop().unwrap_or(tag);
    if !reply.reports_error() {
        return ref_w;
    }
    env.saved_words.push(ref_w);
    let reason = RawWord::atom(reason_atom);
    let msg = alloc_tuple_gc(env, &[tag, ref_w, RawWord::atom(ATOM_ERROR), reason]);
    let ref_w = env.saved_words.pop().unwrap_or(ref_w);
    env.mailbox
        .push_back_preserving(msg, kctx.dir.seq_tokens_used());
    ref_w
}

fn spawn_reply_atom(env: &InterpTurnEnv<'_, '_>) -> RawWord {
    env.atoms.map_or(RawWord::NIL, |atoms| {
        RawWord::atom(atoms.intern("spawn_reply"))
    })
}

/// `erl_create_process` when `alloc_process` finds the process table full: log
/// `Too many processes` to the system logger and raise `error:system_limit`.
fn raise_process_table_full(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<usize, TurnOutcome> {
    crate::beam_ops::report_emulator_error(env, kctx, "Too many processes");
    let system_limit = env
        .atoms
        .map_or(ATOM_BADARG, |atoms| atoms.intern("system_limit"));
    raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(system_limit))
}

/// The spawning process's group leader, which the child inherits
/// (`erl_process.c::erl_create_process`).
fn parent_group_leader(env: &mut InterpTurnEnv<'_, '_>) -> Option<DetachedTerm> {
    let leader = env.heap.group_leader_opt()?;
    Some(DetachedTerm::from_owner(env.heap, leader))
}

/// The process's group leader. One started outside Erlang has `user`, or `init` before
/// `user` runs.
fn group_leader_word(env: &InterpTurnEnv<'_, '_>, dir: &PidSlotDirectory) -> RawWord {
    let registered = |name| dir.whereis_name(env.atoms?.intern(name));
    env.heap
        .group_leader_opt()
        .or_else(|| registered("user"))
        .or_else(|| registered("init"))
        .unwrap_or(env.self_pid)
}

/// What a spawned process runs.
#[derive(Clone, Copy)]
enum SpawnedCode {
    /// Module, function and arity.
    Mfa(u32, u32, usize),
    /// A fun, which OTP starts with `erlang:apply(Fun, [])`.
    Fun,
}

struct SpawnCall {
    code: SpawnedCode,
    /// The argument list or the fun, on the caller's heap.
    term: RawWord,
    opts: SpawnOpts,
    /// The option list as the caller wrote it. Without one, `spawn_link` and
    /// `spawn_monitor` imply theirs.
    opts_term: Option<RawWord>,
    /// `spawn_request`: the caller hears the outcome in a message.
    is_request: bool,
}

/// What `spawn(Fun)` runs: the fun, or `erlang:apply({M, F}, [])` for a `{M, F}` tuple.
fn spawned_fun(env: &mut InterpTurnEnv<'_, '_>, fun_w: RawWord) -> (SpawnedCode, RawWord) {
    match env.atoms {
        Some(atoms) if fun_w.tag() == TAG_TUPLE => (
            SpawnedCode::Mfa(dreamvm_core_word::ATOM_ERLANG, atoms.intern("apply"), 2),
            apply_args(env, fun_w),
        ),
        _ => (SpawnedCode::Fun, fun_w),
    }
}

/// `[Fun, []]`.
fn apply_args(env: &mut InterpTurnEnv<'_, '_>, fun_w: RawWord) -> RawWord {
    env.saved_words.push(fun_w);
    let tail = alloc_cons_gc(env, RawWord::nil(), RawWord::nil());
    let fun_w = env.saved_words.pop().unwrap_or(fun_w);
    alloc_cons_gc(env, fun_w, tail)
}

/// `spawn/3`, `spawn_link/3`, `spawn_monitor/3` and `spawn_opt/4`.
fn spawn_mfa(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    opts: SpawnOpts,
    opts_term: Option<RawWord>,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let (Some(m_atom), Some(f_atom), Some(raw_args)) = (
        env.regs[0].as_atom(),
        env.regs[1].as_atom(),
        unpack_proper_list(env.heap, env.regs[2]),
    ) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let call = SpawnCall {
        code: SpawnedCode::Mfa(m_atom, f_atom, raw_args.len()),
        term: env.regs[2],
        opts,
        opts_term,
        is_request: false,
    };
    spawn_process(env, kctx, pc, reds, call)
}

/// Creates a process and returns its pid, or `{Pid, Ref}` when the caller monitors it.
fn spawn_process(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    call: SpawnCall,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let monitors = call.opts.monitor.is_some();
    match create_process(env, kctx, call) {
        Some((child, Some(ref_id))) if monitors => Ok(alloc_pid_ref_pair_gc(env, child, ref_id)),
        Some((child, _)) => Ok(child),
        None => Err(raise_process_table_full(env, kctx, pc, reds)),
    }
}

/// Creates a process as `erl_create_process` (`erl_process.c`) does. Everything the child
/// can be observed by is in place before its scheduler learns of it: its links and monitors,
/// its sequential trace token, and the reply to a `spawn_request`, which its exit signals
/// therefore follow.
///
/// Returns the child and the reference that names its monitor or request, or `None` when
/// the process table is full.
fn create_process(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: SpawnCall,
) -> Option<(RawWord, Option<u64>)> {
    let SpawnCall {
        code,
        term,
        opts,
        opts_term,
        is_request,
    } = call;
    let parent = env.self_pid;
    let (target_sched, child, slot_idx) = reserve_spawn_pid(env, kctx.dir, &opts.mem, code)?;
    let target = {
        let term = DetachedTerm::from_owner_sharing_literals(env.heap, term);
        match code {
            SpawnedCode::Mfa(mod_atom, fun_atom, arity) => SpawnTarget::BeamMfa {
                mod_atom,
                fun_atom,
                args: term,
                arity,
            },
            SpawnedCode::Fun => SpawnTarget::BeamClosure { fun: term },
        }
    };
    let is_linked = opts.link.is_some();
    if let Some(priority) = opts.link {
        if !kctx.links.contains(&child) {
            kctx.links.push(child);
        }
        if priority {
            ensure_cold_state(env.cold_suspended).prio_links.push(child);
        }
    }
    let seq = crate::trace_ops::begin_seq_spawn(env, kctx);
    let ref_id = match &opts.monitor {
        Some(monitor) => Some(alloc_monitor_ref_id(env, kctx.dir, monitor, Some(child))),
        None => (is_request || seq.is_some()).then(alloc_kernel_ref_id),
    };
    if let (Some(monitor), Some(ref_id)) = (&opts.monitor, ref_id) {
        add_outbound_monitor(env, OriginMonitor::by_id(ref_id, child), monitor);
    }

    let trace = spawn_trace(env, kctx.dir, is_linked);
    let has_seq_tracer = seq.as_ref().is_some_and(|seq| seq.tracer.is_some());
    let is_traced =
        has_seq_tracer || !trace.is_empty() || (*kctx.gates & gate_bits::TRACE_PROCS) != 0;
    // The tag stays rooted at `roots`, the traced call's arguments and options behind it.
    let roots = env.saved_words.len();
    let reply_tag = opts.reply_tag.unwrap_or_else(|| {
        if is_request || is_traced {
            spawn_reply_atom(env)
        } else {
            RawWord::NIL
        }
    });
    env.saved_words.push(reply_tag);
    if is_traced {
        env.saved_words
            .extend([term, opts_term.unwrap_or(RawWord::nil())]);
        if opts_term.is_none()
            && let Some(atoms) = env.atoms
            && let Some(implied) = match (is_linked, opts.monitor.is_some()) {
                (true, _) => Some("link"),
                (_, true) => Some("monitor"),
                _ => None,
            }
        {
            env.saved_words[roots + 2] =
                alloc_cons_gc(env, RawWord::atom(atoms.intern(implied)), RawWord::nil());
        }
        let (m, f, arity) = trace_spawn_call(env, code, is_request, roots + 1);
        if let (Some(seq), Some(ref_id)) = (&seq, ref_id) {
            let leader = group_leader_word(env, kctx.dir);
            let request = (ref_id, leader, (m, f, arity));
            crate::trace_ops::trace_seq_spawn_request(env, kctx, seq, child, request, roots);
        }
        let args = env.saved_words[roots + 1];
        crate::trace_ops::emit_spawn_traces(env, kctx, child, (m, f, args), is_linked, &trace);
    }
    note_inherited_tracers(kctx.dir, child, &trace);

    let seq_token = seq.as_ref().map(|seq| seq.child_token(env, child));
    let replies = if is_request {
        opts.reply.reports_success()
    } else {
        has_seq_tracer
    };
    if replies && let Some(ref_id) = ref_id {
        let ref_w = alloc_local_ref_gc(env, ref_id);
        let fields = [env.saved_words[roots], ref_w, RawWord::atom(ATOM_OK), child];
        let reply = alloc_tuple_gc(env, &fields);
        if let Some(seq) = &seq {
            crate::trace_ops::trace_seq_spawn_reply(env, kctx, seq, child, reply, !is_request);
        }
        if is_request {
            let token = seq_token.as_ref().map(|(_, _, token)| token.clone());
            env.mailbox.push_back_with_seq(reply, token);
        }
    }
    if !is_request && let Some(seq) = &seq {
        seq.absorb_reply(env);
    }
    env.saved_words.truncate(roots);

    if (*kctx.gates & gate_bits::SEQ_CAUSAL) != 0
        && let Some(hop) = crate::provenance::prepare_causal_hop(
            env.cold_suspended,
            parent,
            child,
            kctx.dir,
            env.timer_wheel.current_ms.saturating_mul(1_000_000),
            match code {
                _ if is_request => "spawn_request",
                SpawnedCode::Mfa(..) => "spawn_mfa",
                SpawnedCode::Fun => "spawn_fun",
            },
        )
    {
        let _ = kctx
            .dir
            .send_signal(child, SignalEnvelope::InitCausalToken { token: hop });
    }
    let initial_monitor = opts
        .monitor
        .and(ref_id)
        .map(|ref_id| MonitorEntry::pid(ref_id, parent));
    let spawn = PendingSpawn {
        pid: child,
        slot_idx,
        target,
        initial_link: is_linked.then_some(parent),
        initial_remote_link: None,
        initial_monitor,
        young_cap: opts.young_cap,
        old_cap: kctx.default_old_cap,
        mem_opts: opts.mem,
        group_leader: parent_group_leader(env),
        dictionary: Vec::new(),
        trace,
        seq_token,
        spawn_reply: None,
    };
    if is_traced {
        kctx.events.push(KernelTurnEvent::StartProcess {
            sched_id: target_sched,
            spawn: Box::new(spawn),
        });
    } else {
        kctx.dir.shards[target_sched as usize].enqueue_spawn(spawn);
    }
    Some((child, ref_id))
}

/// The call a spawn's trace events report: OTP starts a fun with `erlang:apply/2` and a
/// request with `erts_internal:spawn_init/1`. Its argument list replaces the spawned term
/// at `root` in the saved words.
fn trace_spawn_call(
    env: &mut InterpTurnEnv<'_, '_>,
    code: SpawnedCode,
    is_request: bool,
    root: usize,
) -> (u32, u32, usize) {
    let intern = |env: &InterpTurnEnv<'_, '_>, name| env.atoms.map_or(0, |a| a.intern(name));
    match code {
        SpawnedCode::Mfa(m, f, _) if is_request => {
            let mfa = [RawWord::atom(m), RawWord::atom(f), env.saved_words[root]];
            let mfa = alloc_tuple_gc(env, &mfa);
            env.saved_words[root] = alloc_cons_gc(env, mfa, RawWord::nil());
            (intern(env, "erts_internal"), intern(env, "spawn_init"), 1)
        }
        SpawnedCode::Mfa(m, f, arity) => (m, f, arity),
        SpawnedCode::Fun => {
            env.saved_words[root] = apply_args(env, env.saved_words[root]);
            (dreamvm_core_word::ATOM_ERLANG, intern(env, "apply"), 2)
        }
    }
}

/// The reference id of a new monitor, which is also an alias when `opts` ask for one. A
/// reply through a `reply_demonitor` alias demonitors `reply_target`: a local pid or port,
/// or `NIL` for a monitor on another node.
fn alloc_monitor_ref_id(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &PidSlotDirectory,
    opts: &MonitorOpts,
    reply_target: Option<RawWord>,
) -> u64 {
    let Some(alias) = opts.alias else {
        return alloc_kernel_ref_id();
    };
    let self_pid = env.self_pid;
    let is_one_shot = alias == MonitorAlias::ReplyDemonitor;
    let cold = ensure_cold_state(env.cold_suspended);
    let mut ref_id = dir.pack_local_alias_ref(self_pid, is_one_shot, opts.priority);
    for _ in 0..65_536 {
        if !cold.active_aliases.contains(&ref_id) {
            break;
        }
        ref_id = dir.pack_local_alias_ref(self_pid, is_one_shot, opts.priority);
    }
    cold.active_aliases.push(ref_id);
    if alias == MonitorAlias::ExplicitUnalias {
        cold.explicit_unalias_aliases.push(ref_id);
    }
    if is_one_shot
        && let Some(target) = reply_target
        && target != self_pid
    {
        cold.monitor_reply_demonitor.push((ref_id, target));
    }
    ref_id
}

/// Records a monitor of a process on another node. Its `'DOWN'` signal brings the tag.
fn add_remote_monitor(env: &mut InterpTurnEnv<'_, '_>, monitor_ref: u64, priority: bool) {
    let cold = ensure_cold_state(env.cold_suspended);
    if priority {
        cold.prio_monitors.push(monitor_ref);
    }
    cold.outbound_monitors
        .push(OriginMonitor::by_id(monitor_ref, RawWord::NIL));
}

/// Ends the alias of a monitor that fires as it is made, unless only `unalias/1` ends it.
fn retire_fired_alias(env: &mut InterpTurnEnv<'_, '_>, opts: &MonitorOpts, monitor_ref: u64) {
    if matches!(
        opts.alias,
        Some(MonitorAlias::Demonitor | MonitorAlias::ReplyDemonitor)
    ) && let Some(cold) = env.cold_suspended.as_mut()
    {
        cold.active_aliases.retain(|&r| r != monitor_ref);
        cold.monitor_reply_demonitor
            .retain(|&(r, _)| r != monitor_ref);
    }
}

/// Records a monitor the process made, with the tag and priority of its `'DOWN'` message.
fn add_outbound_monitor(
    env: &mut InterpTurnEnv<'_, '_>,
    origin: OriginMonitor,
    opts: &MonitorOpts,
) {
    let tag = opts.tag.map(|tag| DetachedTerm::from_owner(env.heap, tag));
    let cold = ensure_cold_state(env.cold_suspended);
    if opts.priority {
        cold.prio_monitors.push(origin.monitor_ref);
    }
    if let Some(tag) = tag {
        cold.monitor_tags.push((origin.monitor_ref, tag));
    }
    cold.outbound_monitors.push(origin);
}

/// `{ConnId, Ref}` as a distribution handle: the connection id and the
/// reference id of the dist entry.
fn read_dhandle(heap: &RegionOwner, handle: RawWord) -> Option<(u32, u64)> {
    if tuple_arity_of(heap, handle)? != 2 {
        return None;
    }
    let (conn, entry) = heap
        .with_turn_read(handle, |read, _| {
            let space = read.space_slice(handle.0);
            let at = handle.ptr_index();
            Some((*space.get(at + 1)?, *space.get(at + 2)?))
        })
        .flatten()?;
    let conn_id = u32::try_from(conn.as_small()?).ok()?;
    Some((conn_id, read_local_ref_id(heap, entry)?))
}

/// The local port number named by a `#Port<0.N>` character list, as
/// `erlang:list_to_port/1` reads it (`bif.c` `list_to_port_1`).
///
/// The `0` is the local node's channel number; no other channel is known. OTP
/// accepts a number up to `ERTS_MAX_INTERNAL_PORT_NUMBER`; a port word holds 46
/// bits of it, so a number of `2^46` or more raises `badarg` here.
fn parse_port_text(heap: &RegionOwner, text: RawWord) -> Option<u64> {
    // OTP copies at most 38 bytes into its parse buffer (`intlist_to_buf`), so a longer
    // list is refused without walking the rest of it.
    const MAX_BYTES: usize = 38;
    let bytes: Vec<u8> = heap
        .with_turn_read(text, |read, _| {
            let mut out = Vec::new();
            let mut cur = text;
            while cur.tag() == TAG_CONS {
                if out.len() == MAX_BYTES {
                    return None;
                }
                let (h, t) = read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
                out.push(h.raw().as_small().and_then(|n| u8::try_from(n).ok())?);
                cur = t.raw();
            }
            cur.is_nil().then_some(out)
        })
        .flatten()?;
    // `list_to_port_1` reads a C string, so a NUL ends the text; the node number
    // accumulates in a wrapping 32-bit word and the port number in a 64-bit one.
    let text = bytes.split(|&b| b == 0).next().unwrap_or(&[]);
    let rest = text.strip_prefix(b"#Port<")?;
    let digits = |s: &[u8]| s.iter().take_while(|b| b.is_ascii_digit()).count();
    let n = digits(rest);
    if n == 0 {
        return None;
    }
    let channel = rest[..n].iter().fold(0_u32, |acc, &b| {
        acc.wrapping_mul(10).wrapping_add(u32::from(b - b'0'))
    });
    let rest = rest[n..].strip_prefix(b".")?;
    let n = digits(rest);
    if n == 0 {
        return None;
    }
    let number = rest[..n].iter().fold(0_u64, |acc, &b| {
        acc.wrapping_mul(10).wrapping_add(u64::from(b - b'0'))
    });
    if &rest[n..] != b">" || channel != 0 {
        return None;
    }
    Some(number)
}

pub(crate) fn alloc_local_ref_gc(env: &mut InterpTurnEnv<'_, '_>, ref_id: u64) -> RawWord {
    if env.heap.young_top + 2 > env.heap.young.len() {
        gc_turn_roots(env, None, 2);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::local_ref_header();
    env.heap.young[top + 1] = RawWord(ref_id);
    env.heap.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

fn alloc_pid_ref_pair_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    child_pid: RawWord,
    mon_ref_id: u64,
) -> RawWord {
    if env.heap.young_top + 5 > env.heap.young.len() {
        gc_turn_roots(env, None, 5);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::local_ref_header();
    env.heap.young[top + 1] = RawWord(mon_ref_id);
    let ref_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    env.heap.young[top + 2] = RawWord::tuple_header(2);
    env.heap.young[top + 3] = child_pid;
    env.heap.young[top + 4] = ref_w;
    env.heap.young_top = top + 5;
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top + 2)
}

/// Whether `term` is a 2-tuple whose first element is the atom `tag`.
fn is_tuple2_tagged(env: &InterpTurnEnv<'_, '_>, term: RawWord, tag: u32) -> bool {
    term.tag() == dreamvm_core_word::TAG_TUPLE
        && env
            .heap
            .with_turn_read(term, |read, bw| {
                (read.tuple_arity(bw)? == 2)
                    .then(|| read.tuple_element_1based(bw, 1))
                    .flatten()
                    .and_then(|first| first.as_atom())
            })
            .flatten()
            == Some(tag)
}

fn eval_process_flag(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let flag_w = env.regs[0];
    let val_w = env.regs[1];
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    // A flag `process_flag_2` does not know reaches `process_flag_aux`, which names
    // it `badopt` in the `error_info` (bif.c); `{monitor_nodes, _}` is its own case.
    let monitor_nodes = atoms.intern("monitor_nodes");
    let Some(flag_str) = flag_w.as_atom().and_then(|id| atoms.resolve(id)) else {
        let cause = (!is_tuple2_tagged(env, flag_w, monitor_nodes)).then_some("badopt");
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            cause,
        ));
    };
    match flag_str.as_str() {
        "trap_exit" => {
            let new_bool = if val_w == RawWord::atom(ATOM_TRUE) {
                true
            } else if val_w == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let prev = *kctx.trap_exit;
            *kctx.trap_exit = new_bool;
            // Publish now: a Rust home resuming in this same turn reads it.
            if let Some(slot) = kctx.dir.slot_for_pid(env.self_pid) {
                let bit = u32::from(new_bool);
                if bit != 0 {
                    slot.proc_flags_bits
                        .fetch_or(dreamvm_core_actor::PROC_FLAG_TRAP_EXIT, Ordering::Release);
                } else {
                    slot.proc_flags_bits
                        .fetch_and(!dreamvm_core_actor::PROC_FLAG_TRAP_EXIT, Ordering::Release);
                }
            }
            Ok(bool_word(prev))
        }
        // `process_flag(scheduler, N)` (`bif.c`): 0 unbinds; the reply is the previous
        // binding. The caller moves to scheduler `N` when its turn ends.
        "scheduler" => {
            let Some(n) = parse_bound_scheduler(val_w, kctx.dir.num_schedulers()) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = core::mem::replace(&mut cold.bound_scheduler, n);
            Ok(RawWord::small(i64::from(prev)))
        }
        "max_heap_size" => {
            // `process_flag_2` (`bif.c`): a nonzero size below the process's
            // `min_heap_size` is a `badarg`.
            let min_heap = env
                .cold_suspended
                .as_ref()
                .map_or(crate::beam_ops::system_min_heap_size(env), |c| {
                    c.min_heap_size as usize
                });
            let Some(new) =
                parse_max_heap_opt(env, val_w, crate::beam_ops::system_max_heap_size(env))
                    .filter(|m| m.size == 0 || m.size >= min_heap as u64)
            else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = core::mem::replace(&mut cold.max_heap, new);
            Ok(crate::beam_ops::alloc_max_heap_size_map(env, atoms, prev))
        }
        "save_calls" => {
            // OTP accepts `0..=10000` and answers the previous depth; a bad depth
            // is reported with cause `none` (`process_flag_aux` in `bif.c`).
            let Some(depth) = val_w
                .as_small()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|&n| n <= 10_000)
            else {
                return Err(crate::beam_ops::raise_bif_cause(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("none"),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = set_save_calls_depth(cold, depth);
            update_jit_exclude_gate(kctx.gates, Some(cold));
            Ok(RawWord::small(i64::from(prev)))
        }
        "min_bin_vheap_size" => {
            let Some(words) = val_w.as_small().filter(|&n| n >= 0) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            // Only the floor changes; the current virtual heaps keep their sizes.
            let system = crate::beam_ops::system_min_bin_vheap_size(env.code_server);
            let floor = crate::beam_ops::process_min_bin_vheap_size(words as usize, system);
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = cold.min_bin_vheap_size;
            cold.min_bin_vheap_size = floor as u64;
            Ok(RawWord::small(prev as i64))
        }
        "min_heap_size" => {
            let Some(words) = val_w.as_small().filter(|&n| n >= 0) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = cold.min_heap_size;
            cold.min_heap_size = words as u64;
            Ok(RawWord::small(prev as i64))
        }
        "error_handler" => {
            let Some(new_mod) = val_w.as_atom() else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let default_eh = atoms.intern("error_handler");
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = cold.error_handler.unwrap_or(default_eh);
            cold.error_handler = Some(new_mod);
            Ok(RawWord::atom(prev))
        }
        "priority" => {
            let Some(level) = val_w
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .and_then(|n| dreamvm_core_actor::ProcessPriority::from_name(&n))
            else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let prev = core::mem::replace(&mut cold.priority, level);
            Ok(RawWord::atom(atoms.intern(prev.name())))
        }
        "message_queue_data" => {
            let Some(ma) = val_w.as_atom() else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let Some(off_heap) = parse_message_queue_data(atoms, RawWord::atom(ma)) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let was_off_heap = env
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.off_heap_message_queue);
            if off_heap != was_off_heap {
                ensure_cold_state(env.cold_suspended).off_heap_message_queue = off_heap;
            }
            if let Some(slot) = kctx.dir.slot_for_pid(env.self_pid) {
                slot.set_off_heap_message_queue(off_heap);
            }
            Ok(message_queue_data_atom(atoms, was_off_heap))
        }
        "sensitive" => {
            let on = if val_w == RawWord::atom(ATOM_TRUE) {
                true
            } else if val_w == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let cold = ensure_cold_state(env.cold_suspended);
            let was = core::mem::replace(&mut cold.sensitive, on);
            dreamvm_core_actor::refresh_trace_gates(kctx.gates, cold);
            Ok(bool_word(was))
        }
        "async_dist" => {
            let on = val_w == RawWord::atom(ATOM_TRUE);
            if !on && val_w != RawWord::atom(ATOM_FALSE) {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            }
            // The distribution reads the flag when this turn sends.
            if let Some(slot) = kctx.dir.slot_for_pid(env.self_pid) {
                if on {
                    slot.proc_flags_bits
                        .fetch_or(PROC_FLAG_ASYNC_DIST, Ordering::AcqRel);
                } else {
                    slot.proc_flags_bits
                        .fetch_and(!PROC_FLAG_ASYNC_DIST, Ordering::AcqRel);
                }
            }
            let cold = ensure_cold_state(env.cold_suspended);
            Ok(bool_word(core::mem::replace(&mut cold.async_dist, on)))
        }
        "fullsweep_after" => {
            let Some(n) = val_w.as_small().and_then(|n| u32::try_from(n).ok()) else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let prev = crate::interp::fullsweep_after(env);
            ensure_cold_state(env.cold_suspended).fullsweep_after = Some(n);
            Ok(RawWord::small(prev as i64))
        }
        _ => Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("badopt"),
        )),
    }
}

/// Trap payload of a process parked on another process's `process_info` or
/// `trace_info` reply.
pub(crate) const PROCESS_INFO_WAIT_TRAP: u64 = u64::from_be_bytes(*b"PINFWAIT");

/// Trap payload of a process parked in a `port_control/3` call that its driver
/// finishes off the scheduler ([`PortControlWait`]).
const PORT_CONTROL_WAIT_TRAP: u64 = u64::from_be_bytes(*b"PCTLWAIT");

/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks for
/// `trace_info(Pid, Item)` rather than `process_info/1,2`.
pub(crate) const TRACE_INFO_ASK: u8 = 0;

/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks for an
/// `erl_debugger` inspection of a suspended process.
pub(crate) const DEBUGGER_INSPECT_ASK: u8 = u8::MAX;
/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks for
/// `dreamvm_debug:shadow_stack(Pid)` on a foreign live process.
pub(crate) const SHADOW_STACK_INSPECT_ASK: u8 = u8::MAX - 1;
/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks for
/// `dreamvm_debug:lineage(Pid)` on a foreign live process.
pub(crate) const LINEAGE_INSPECT_ASK: u8 = u8::MAX - 2;
/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks `target`
/// to apply `process_flag(Pid, save_calls, Depth)` and reply `{ok, Prev}`.
pub(crate) const SET_SAVE_CALLS_ASK: u8 = u8::MAX - 3;
/// The `arity` of a [`SignalEnvelope::ProcessInfoRequest`] that asks for
/// `dreamvm:context_info(Pid)` on a foreign live process.
pub(crate) const CAUSAL_CONTEXT_INSPECT_ASK: u8 = u8::MAX - 4;

/// Sets the `save_calls` depth and returns the previous one. Each call starts a fresh
/// buffer (`process_flag_aux` allocates a new one), so a disabled or shrunk history
/// releases its storage.
fn set_save_calls_depth(cold: &mut dreamvm_core_actor::ColdSuspendedState, depth: u16) -> u16 {
    cold.last_calls = std::collections::VecDeque::new();
    core::mem::replace(&mut cold.save_calls, depth)
}

pub(crate) fn update_jit_exclude_gate(
    gates: &mut u32,
    cold: Option<&dreamvm_core_actor::ColdSuspendedState>,
) {
    let needs_exclude =
        (*gates & gate_bits::INTERP_REQUIRED_MASK) != 0 || cold.is_some_and(|c| c.save_calls > 0);
    if needs_exclude {
        *gates |= gate_bits::JIT_EXCLUDE;
    } else {
        *gates &= !gate_bits::JIT_EXCLUDE;
    }
}

fn eval_process_flag_3(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let target = env.regs[0];
    let flag_w = env.regs[1];
    let val_w = env.regs[2];
    if target != env.self_pid
        && let Some(reply) = env
            .cold_suspended
            .as_mut()
            .and_then(|c| c.process_info_reply.take())
    {
        let reply_w = reply.materialize_into(env.heap);
        if let Some([_, result]) = tuple2_elements(env.heap, reply_w) {
            return Ok(result);
        }
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            None,
        ));
    }
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    if target.as_pid().is_none() {
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            None,
        ));
    }
    if flag_w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() != Some("save_calls") {
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("badopt"),
        ));
    }
    let Some(depth) = val_w
        .as_small()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&n| n <= 10_000)
    else {
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("none"),
        ));
    };
    if target == env.self_pid {
        let cold = ensure_cold_state(env.cold_suspended);
        let prev = set_save_calls_depth(cold, depth);
        update_jit_exclude_gate(kctx.gates, Some(cold));
        return Ok(RawWord::small(i64::from(prev)));
    }
    if !kctx.dir.is_alive(target) || kctx.dir.slot_for_pid(target).is_none() {
        return Err(crate::beam_ops::raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            None,
        ));
    }
    Err(park_on_target_answer(
        env,
        kctx,
        pc,
        reds,
        target,
        DetachedTerm::immediate(RawWord::small(i64::from(depth))),
        SET_SAVE_CALLS_ASK,
    ))
}

/// Asks the BEAM process `target` to answer `items` between its turns, after every
/// signal this process sent it earlier, and parks this process as a trap until the
/// reply arrives. The parked call re-runs (a dynamic `apply` restoring its own
/// registers first) and takes the reply from `process_info_reply`.
pub(crate) fn park_on_target_answer(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    target: RawWord,
    items: DetachedTerm,
    arity: u8,
) -> Result<usize, TurnOutcome> {
    let cold = ensure_cold_state(env.cold_suspended);
    if cold.process_info_wait.is_none() {
        cold.process_info_wait = Some(target);
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target,
            signal: SignalEnvelope::ProcessInfoRequest {
                requester: env.self_pid,
                items,
                arity,
            },
            dead_reply: None,
        });
    }
    *env.pc = pc as u32;
    *env.reductions_left = reds;
    Err(TurnOutcome {
        kind: dreamvm_core_actor::TurnKind::Trap,
        payload: PROCESS_INFO_WAIT_TRAP,
    })
}

/// The items `process_info/2` knows (`pi_arg2ix`, erl_bif_info.c).
const PROCESS_INFO_ITEMS: &[&str] = &[
    "registered_name",
    "current_function",
    "initial_call",
    "status",
    "messages",
    "message_queue_len",
    "links",
    "monitors",
    "monitored_by",
    "dictionary",
    "trap_exit",
    "error_handler",
    "heap_size",
    "stack_size",
    "memory",
    "garbage_collection",
    "group_leader",
    "reductions",
    "priority",
    "trace",
    "binary",
    "sequential_trace_token",
    "catchlevel",
    "backtrace",
    "last_calls",
    "total_heap_size",
    "suspending",
    "min_heap_size",
    "min_bin_vheap_size",
    "max_heap_size",
    "current_location",
    "current_stacktrace",
    "magic_ref",
    "fullsweep_after",
    "garbage_collection_info",
    "message_queue_data",
    "async_dist",
    "parent",
    "label",
    "priority_messages",
];

/// Whether `items` is a `process_info/2` item, `{dictionary, Key}`, or a proper list
/// of them.
fn process_info_items_valid(env: &InterpTurnEnv<'_, '_>, items: RawWord) -> bool {
    let Some(atoms) = env.atoms else {
        return false;
    };
    let one = |w: RawWord| {
        if let Some(a) = w.as_atom() {
            return atoms
                .resolve(a)
                .is_some_and(|n| PROCESS_INFO_ITEMS.contains(&n.as_str()));
        }
        tuple2_elements(env.heap, w).is_some_and(|[k, _]| {
            k.as_atom()
                .and_then(|a| atoms.resolve(a))
                .is_some_and(|n| n == "dictionary")
        })
    };
    if items.is_nil() || items.tag() == TAG_CONS {
        return unpack_proper_list(env.heap, items).is_some_and(|l| l.into_iter().all(one));
    }
    one(items)
}

fn eval_process_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    if env.regs[0] == env.self_pid {
        *reds = reds.saturating_sub(handle_own_signals_for_info(env, kctx));
    }
    let reds = *reds;
    let target = env.regs[0];
    // A pid of this node's earlier incarnation is a process that is gone.
    let stale = external_id_kind_of(env.heap, target)
        == Some(dreamvm_core_heap::etf_wire::EXT_KIND_PID)
        && external_names_this_node(env, kctx, target);
    if stale {
        return if arity == 1 || process_info_items_valid(env, env.regs[1]) {
            Ok(RawWord::atom(ATOM_UNDEFINED))
        } else {
            Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ))
        };
    }
    if target.as_pid().is_none() || env.atoms.is_none() {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }
    if arity == 2 && !process_info_items_valid(env, env.regs[1]) {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }
    if target != env.self_pid {
        // A re-run call takes the reply its request produced.
        if let Some(reply) = env
            .cold_suspended
            .as_mut()
            .and_then(|c| c.process_info_reply.take())
        {
            let reply_w = reply.materialize_into(env.heap);
            match tuple2_elements(env.heap, reply_w) {
                Some([_, result]) => return Ok(result),
                None if reply_w == RawWord::atom(ATOM_UNDEFINED) => return Ok(reply_w),
                // A non-BEAM home answers from its published telemetry below.
                None if reply_w.is_nil() => {}
                None => {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            }
        } else if !kctx.dir.is_alive(target) {
            return Ok(RawWord::atom(ATOM_UNDEFINED));
        } else if kctx.dir.slot_for_pid(target).is_some() {
            // `process_info_aux` on another process is a signal-ordered request
            // (`erts_proc_sig_send_process_info_request`): the target answers after
            // every signal this process sent it earlier, a Rust home from its own
            // state too. A home that cannot answer replies `[]`, and its
            // published telemetry answers instead.
            let items = if arity == 2 {
                DetachedTerm::from_owner(env.heap, env.regs[1])
            } else {
                DetachedTerm::immediate(RawWord::nil())
            };
            return Err(park_on_target_answer(
                env, kctx, pc, reds, target, items, arity,
            ));
        }
    }
    let item_w = env.regs[1];
    match compute_process_info(env, kctx, pc, reds, target, arity, item_w, "running") {
        Some(result) => Ok(result),
        None => Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )),
    }
}

/// Handles the signals the process has sent itself before `process_info/1,2` reads its
/// own state, and returns the reductions that costs (`pi_maybe_flush_signals`,
/// erl_bif_info.c). Handling them costs `cnt / ERTS_SIG_REDS_CNT_FACTOR + 1`
/// (`erts_proc_sig_handle_incoming`, erl_proc_sig_queue.c, with a factor of 4), where
/// a message adds nothing to `cnt` and an alias message or an exit signal adds 2: one
/// from its handler (`handle_altact_msg`, `handle_exit_signal`) and one from the loop.
fn handle_own_signals_for_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
) -> u32 {
    let self_pid = env.self_pid;
    let mut pending = false;
    let mut cnt = 0u32;
    for ev in kctx.events.iter() {
        match ev {
            KernelTurnEvent::Send { target, .. }
            | KernelTurnEvent::TracedSend { target, .. }
            | KernelTurnEvent::CausalSend { target, .. }
            | KernelTurnEvent::HeldSelfSend { target }
                if *target == self_pid =>
            {
                pending = true;
            }
            KernelTurnEvent::Exit { target, .. } if *target == self_pid => {
                pending = true;
                cnt += 2;
            }
            KernelTurnEvent::AliasSend { alias_ref, .. }
            | KernelTurnEvent::TracedAliasSend { alias_ref, .. }
            | KernelTurnEvent::CausalAliasSend { alias_ref, .. }
            | KernelTurnEvent::AliasExit { alias_ref, .. }
                if dreamvm_core_actor::alias_matches_pid(*alias_ref, self_pid) =>
            {
                pending = true;
                cnt += 2;
            }
            _ => {}
        }
    }
    if !pending {
        return 0;
    }
    flush_self_turn_signals(env, kctx, false);
    cnt / 4 + 1
}

/// The `process_info/1,2` result for `target` as seen by the running process, or
/// `None` for an argument OTP rejects with `badarg`. It never raises, so a target
/// can evaluate a request against its own state.
#[allow(clippy::too_many_arguments)]
fn compute_process_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    target: RawWord,
    arity: u8,
    item_w: RawWord,
    self_status: &str,
) -> Option<RawWord> {
    let atoms = env.atoms?;
    if arity == 1 {
        // `pi_1_keys` (erl_bif_info.c), led by `registered_name` when the process
        // has one.
        let registered = kctx.dir.registered_name_of(target).is_some();
        let defaults = [
            "current_function",
            "initial_call",
            "status",
            "message_queue_len",
            "links",
            "dictionary",
            "trap_exit",
            "error_handler",
            "priority",
            "group_leader",
            "total_heap_size",
            "heap_size",
            "stack_size",
            "reductions",
            "garbage_collection",
            "suspending",
        ];
        let keys: Vec<&str> = registered
            .then_some("registered_name")
            .into_iter()
            .chain(defaults)
            .collect();
        let mut list = RawWord::nil();
        for &k in keys.iter().rev() {
            let k_atom = atoms.intern(k);
            // The item may collect; keep the list built so far rooted.
            env.saved_words.push(list);
            let pair = eval_one_process_info_item(
                env,
                kctx,
                pc,
                reds,
                target,
                k_atom,
                k,
                true,
                self_status,
            );
            list = env.saved_words.pop().unwrap_or(RawWord::nil());
            if let Some(pair) = pair {
                list = alloc_cons_gc(env, pair, list);
            }
        }
        return Some(list);
    }

    if let Some(item_atom) = item_w.as_atom()
        && let Some(item_str) = atoms.resolve(item_atom)
        && let Some(pair) = eval_one_process_info_item(
            env,
            kctx,
            pc,
            reds,
            target,
            item_atom,
            item_str.as_str(),
            false,
            self_status,
        )
    {
        return Some(pair);
    }
    if let Some(dict_pair) = eval_dict_tuple_process_info_item(env, atoms, target, item_w) {
        return Some(dict_pair);
    }
    if let Some(item_list) = unpack_proper_list(env.heap, item_w) {
        // Each item may collect, so the requested items and the pairs built
        // so far stay rooted in `saved_words` and are re-read after every
        // evaluation: items at `base..base + n`, pairs after them.
        let n = item_list.len();
        // OTP reads `messages` first, and for a sensitive process records an
        // empty queue that `message_queue_len` then reports (`process_info_aux`).
        let hidden_queue =
            is_sensitive(env) && item_list.contains(&RawWord::atom(atoms.intern("messages")));
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(&item_list);
        for idx in 0..n {
            let kw = env.saved_words[base + idx];
            if let Some(dp) = eval_dict_tuple_process_info_item(env, atoms, target, kw) {
                env.saved_words.push(dp);
                continue;
            }
            let pair = kw.as_atom().and_then(|ka| {
                let ks = atoms.resolve(ka)?;
                if hidden_queue && ks == "message_queue_len" {
                    return Some(alloc_tuple_gc(env, &[kw, RawWord::small(0)]));
                }
                eval_one_process_info_item(
                    env,
                    kctx,
                    pc,
                    reds,
                    target,
                    ka,
                    ks.as_str(),
                    true,
                    self_status,
                )
            });
            let Some(pair) = pair else {
                env.saved_words.truncate(base);
                return None;
            };
            env.saved_words.push(pair);
        }
        let mut list = RawWord::nil();
        for i in (0..n).rev() {
            let item = env.saved_words[base + n + i];
            list = alloc_cons_gc(env, item, list);
        }
        env.saved_words.truncate(base);
        return Some(list);
    }
    None
}

fn eval_dict_tuple_process_info_item(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    target: RawWord,
    item_w: RawWord,
) -> Option<RawWord> {
    if item_w.tag() != dreamvm_core_word::TAG_TUPLE {
        return None;
    }
    let dict_key = env
        .heap
        .with_turn_read(item_w, |read, bw| {
            if read.tuple_arity(bw)? != 2 {
                return None;
            }
            let tag_a = read.tuple_element_1based(bw, 1)?.as_atom()?;
            if atoms.resolve(tag_a)?.as_str() != "dictionary" {
                return None;
            }
            Some(read.tuple_element_1based(bw, 2)?.raw())
        })
        .flatten()?;
    // A sensitive process hides its dictionary (`ERTS_PI_IX_DICTIONARY_LOOKUP`).
    let val = if target == env.self_pid && !is_sensitive(env) {
        crate::beam_ops::pdict_get_one(env, dict_key)
    } else {
        RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED)
    };
    env.saved_words.push(val);
    env.saved_words.push(dict_key);
    let dk = env.saved_words.pop().unwrap_or(dict_key);
    let dict_atom = RawWord::atom(atoms.intern("dictionary"));
    let key_tup = alloc_tuple_gc(env, &[dict_atom, dk]);
    let v_reloc = env.saved_words.pop().unwrap_or(val);
    Some(alloc_tuple_gc(env, &[key_tup, v_reloc]))
}

/// `process_flag(sensitive, true)` is set on the running process.
fn is_sensitive(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended.as_deref().is_some_and(|c| c.sensitive)
}

#[allow(clippy::too_many_arguments)]
fn eval_one_process_info_item(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    target: RawWord,
    key_atom: u32,
    key_str: &str,
    in_list: bool,
    self_status: &str,
) -> Option<RawWord> {
    let atoms = env.atoms?;
    if key_str == "registered_name" {
        let reg_opt = kctx.dir.registered_name_of(target);
        return match reg_opt {
            Some(na) => Some(alloc_tuple_gc(
                env,
                &[RawWord::atom(key_atom), RawWord::atom(na)],
            )),
            None if in_list => Some(alloc_tuple_gc(
                env,
                &[RawWord::atom(key_atom), RawWord::nil()],
            )),
            None => Some(RawWord::nil()),
        };
    }
    let own_state = target == env.self_pid;
    let val_w = if own_state {
        match key_str {
            // A sensitive process shows no messages, dictionary or stack
            // (erl_bif_info.c).
            "dictionary" if is_sensitive(env) => RawWord::nil(),
            "messages" if is_sensitive(env) => RawWord::nil(),
            "dictionary" => crate::beam_ops::pdict_get_all(env),
            "sequential_trace_token" => crate::trace_ops::own_seq_token_word(env, kctx),
            "reductions" => {
                let (overdraft, virtual_reds) =
                    env.cold_suspended.as_ref().map_or((0, 0), |cold| {
                        (cold.reductions_overdraft, cold.virtual_reds)
                    });
                let spent = u64::from(
                    kctx.turn_budget
                        .saturating_sub(reds)
                        .saturating_sub(virtual_reds),
                ) + overdraft;
                RawWord::small(kctx.total_reds_base.saturating_add(spent) as i64)
            }
            "heap_size" => RawWord::small(env.heap.young.len() as i64),
            "total_heap_size" => RawWord::small(env.heap.total_heap_words() as i64),
            "stack_size" => {
                let top_words = if kctx.answering_for_rust_home {
                    0
                } else {
                    env.stack_words()
                };
                let parked_words: usize = env.cold_suspended.as_ref().map_or(0, |c| {
                    c.caller_frames
                        .iter()
                        .map(|f| match f {
                            dreamvm_core_actor::ParkedActivation::Beam(b) => {
                                dreamvm_core_actor::stack_words(
                                    &b.beam.saved_words,
                                    &b.beam.call_frames,
                                )
                            }
                            dreamvm_core_actor::ParkedActivation::Native(_) => 0,
                        })
                        .sum()
                });
                RawWord::small((top_words + parked_words) as i64)
            }
            "garbage_collection" => {
                let (min_bv, min_h) = env
                    .cold_suspended
                    .as_ref()
                    .map_or((46_422i64, 233i64), |c| {
                        (c.min_bin_vheap_size as i64, c.min_heap_size as i64)
                    });
                let entries = [
                    (atoms.intern("min_bin_vheap_size"), min_bv),
                    (atoms.intern("min_heap_size"), min_h),
                    (
                        atoms.intern("fullsweep_after"),
                        crate::interp::fullsweep_after(env) as i64,
                    ),
                    (atoms.intern("minor_gcs"), env.heap.minor_gc_count as i64),
                ];
                let max_heap = env
                    .cold_suspended
                    .as_ref()
                    .map_or(MaxHeapSize::DEFAULT, |c| c.max_heap);
                gc_settings_list(env, atoms, max_heap, &entries)
            }
            "max_heap_size" => {
                let max_heap = env
                    .cold_suspended
                    .as_ref()
                    .map_or(MaxHeapSize::DEFAULT, |c| c.max_heap);
                alloc_max_heap_size_map_settled(env, atoms, max_heap)
            }
            "message_queue_data" => message_queue_data_atom(
                atoms,
                env.cold_suspended
                    .as_ref()
                    .is_some_and(|c| c.off_heap_message_queue),
            ),
            "binary" => {
                let infos = env.heap.bins.live_binary_infos();
                let mut list = RawWord::nil();
                let box_u64 = |env: &mut InterpTurnEnv<'_, '_>, v: u64| -> RawWord {
                    if v <= dreamvm_core_word::SMALL_MAX as u64 {
                        RawWord::small(v as i64)
                    } else {
                        let mut word = RawWord::small(0);
                        let ov = env
                            .heap
                            .with_heap_mut(|h| {
                                word = dreamvm_core_heap::bigint::from_u64(h, v);
                            })
                            .and_then(|(_, ov)| ov);
                        if let Some(ov) = ov {
                            env.heap
                                .absorb_overflow(ov, 0, core::slice::from_mut(&mut word));
                        }
                        word
                    }
                };
                for &(id, sz, rc) in infos.iter().rev() {
                    env.saved_words.push(list);
                    let id_w = box_u64(env, id);
                    env.saved_words.push(id_w);
                    let sz_w = box_u64(env, sz as u64);
                    env.saved_words.push(sz_w);
                    let rc_w = box_u64(env, rc as u64);
                    let sz_reloc = env.saved_words.pop().unwrap_or(sz_w);
                    let id_reloc = env.saved_words.pop().unwrap_or(id_w);
                    let t = alloc_tuple_gc(env, &[id_reloc, sz_reloc, rc_w]);
                    let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                    list = alloc_cons_gc(env, t, prev);
                }
                list
            }
            // OTP reports a process in `erlang:hibernate/3` there, with an empty stack.
            "current_location" if hibernated_without_stack(env) => alloc_tuple_gc(
                env,
                &[
                    RawWord::atom(dreamvm_core_word::ATOM_ERLANG),
                    RawWord::atom(atoms.intern("hibernate")),
                    RawWord::small(3),
                    RawWord::nil(),
                ],
            ),
            "current_location" if kctx.answering_for_rust_home => {
                let native_mfa = env
                    .cold_suspended
                    .as_deref()
                    .and_then(|c| match c.caller_frames.last() {
                        Some(dreamvm_core_actor::ParkedActivation::Beam(b)) => {
                            let (m, f, a) = b.call_site.callee_mfa;
                            Some((m, f, i64::from(a)))
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        kctx.dir
                            .slot_for_pid(target)
                            .and_then(|s| s.current_mfa())
                            .map(|(m, f, ar)| (m, f, i64::from(ar.max(0))))
                    });
                match native_mfa {
                    Some((m, f, ar)) => alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(m),
                            RawWord::atom(f),
                            RawWord::small(ar),
                            RawWord::nil(),
                        ],
                    ),
                    None => RawWord::atom(ATOM_UNDEFINED),
                }
            }
            "current_location" => match env.module.function_containing_pc(pc as u32) {
                Some(f) => {
                    let loc = crate::beam_ops::frame_location(
                        env.atoms,
                        env.module,
                        pc as u32,
                        f.func_info_pc,
                    );
                    let (m, fun, arity) = (env.module.name_atom, f.fun_atom, f.arity);
                    let mut info = RawWord::nil();
                    if let Some((file, line)) = loc {
                        if line > 0 {
                            let line_tup = alloc_tuple_gc(
                                env,
                                &[
                                    RawWord::atom(atoms.intern("line")),
                                    RawWord::small(line.into()),
                                ],
                            );
                            info = alloc_cons_gc(env, line_tup, info);
                        }
                        env.saved_words.push(info);
                        let chars = crate::beam_ops::alloc_utf8_charlist_gc(env, &file);
                        let file_tup =
                            alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("file")), chars]);
                        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                        info = alloc_cons_gc(env, file_tup, tail);
                    }
                    env.saved_words.push(info);
                    let info = env.saved_words.pop().unwrap_or(RawWord::nil());
                    alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(m),
                            RawWord::atom(fun),
                            RawWord::small(i64::from(arity)),
                            info,
                        ],
                    )
                }
                None => RawWord::atom(ATOM_UNDEFINED),
            },
            // The number of active catches (`p->catches`).
            "catchlevel" => {
                let parked_catches: usize = env.cold_suspended.as_ref().map_or(0, |c| {
                    c.caller_frames
                        .iter()
                        .map(|f| match f {
                            dreamvm_core_actor::ParkedActivation::Beam(b) => {
                                b.beam.catch_frames.len()
                            }
                            dreamvm_core_actor::ParkedActivation::Native(_) => 0,
                        })
                        .sum()
                });
                RawWord::small((env.catch_frames.len() + parked_catches) as i64)
            }
            // `false` until `process_flag(save_calls, N)` gives the process a buffer;
            // then its calls, oldest first: `{M, F, A}`, `send`, `'receive'` or `timeout`.
            "last_calls" => {
                let calls: Option<Vec<dreamvm_core_actor::SavedCall>> = env
                    .cold_suspended
                    .as_ref()
                    .filter(|c| c.save_calls > 0)
                    .map(|c| c.last_calls.iter().copied().collect());
                match calls {
                    None => RawWord::atom(ATOM_FALSE),
                    Some(calls) => {
                        let mut list = RawWord::nil();
                        for call in calls.into_iter().rev() {
                            // The list so far stays rooted while the entry allocates.
                            env.saved_words.push(list);
                            let entry = match call {
                                dreamvm_core_actor::SavedCall::Export {
                                    module,
                                    function,
                                    arity,
                                } => alloc_tuple_gc(
                                    env,
                                    &[
                                        RawWord::atom(module),
                                        RawWord::atom(function),
                                        RawWord::small(i64::from(arity)),
                                    ],
                                ),
                                dreamvm_core_actor::SavedCall::Send => {
                                    RawWord::atom(atoms.intern("send"))
                                }
                                dreamvm_core_actor::SavedCall::Receive => {
                                    RawWord::atom(atoms.intern("receive"))
                                }
                                dreamvm_core_actor::SavedCall::Timeout => {
                                    RawWord::atom(atoms.intern("timeout"))
                                }
                            };
                            list = env.saved_words.pop().unwrap_or(list);
                            list = alloc_cons_gc(env, entry, list);
                        }
                        list
                    }
                }
            }
            // The magic references the process heap holds; DREAM lists none.
            "magic_ref" => RawWord::nil(),
            "async_dist" => bool_word(env.cold_suspended.as_ref().is_some_and(|c| c.async_dist)),
            "parent" => kctx
                .dir
                .slot_for_pid(target)
                .and_then(|s| s.parent_pid())
                .unwrap_or(RawWord::atom(ATOM_UNDEFINED)),
            // The label `proc_lib:set_label/1` stores under `'$process_label'`.
            "label" => {
                let key = RawWord::atom(atoms.intern("$process_label"));
                crate::beam_ops::pdict_get_one(env, key)
            }
            "fullsweep_after" => RawWord::small(crate::interp::fullsweep_after(env) as i64),
            // The tracee flags, in DREAM's own bit layout; `0` when untraced.
            "trace" => RawWord::small(
                env.cold_suspended
                    .as_ref()
                    .map_or(0, |c| {
                        dreamvm_core_actor::tracers_with(c, u32::MAX)
                            .fold(0, |acc, (_, flags, _)| acc | flags)
                    })
                    .into(),
            ),
            "current_function" if kctx.answering_for_rust_home => {
                let native_mfa = env
                    .cold_suspended
                    .as_deref()
                    .and_then(|c| match c.caller_frames.last() {
                        Some(dreamvm_core_actor::ParkedActivation::Beam(b)) => {
                            let (m, f, a) = b.call_site.callee_mfa;
                            Some((m, f, i64::from(a)))
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        kctx.dir
                            .slot_for_pid(target)
                            .and_then(|s| s.current_mfa())
                            .map(|(m, f, ar)| (m, f, i64::from(ar)))
                    });
                match native_mfa {
                    Some((m, f, ar)) => alloc_tuple_gc(
                        env,
                        &[RawWord::atom(m), RawWord::atom(f), RawWord::small(ar)],
                    ),
                    None => RawWord::atom(ATOM_UNDEFINED),
                }
            }
            "current_function" => {
                // A process in `erlang:hibernate/3` is reported there until it wakes, though
                // its pc already names the function it will resume in. One in
                // `erlang:hibernate/0` is in the function that called it.
                let hibernated = hibernated_without_stack(env);
                // Another process stopped before a BIF's body is in that BIF.
                let stopped_bif = (self_status != "running")
                    .then(|| crate::erl_debugger::stopped_before_bif(env))
                    .flatten();
                if hibernated {
                    alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(dreamvm_core_word::ATOM_ERLANG),
                            RawWord::atom(atoms.intern("hibernate")),
                            RawWord::small(3),
                        ],
                    )
                } else if let Some((m, f, a)) = stopped_bif {
                    alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(m),
                            RawWord::atom(f),
                            RawWord::small(i64::from(a)),
                        ],
                    )
                } else if let Some((m, f, a)) = env.module.current_mfa(pc as u32) {
                    alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(m),
                            RawWord::atom(f),
                            RawWord::small(i64::from(a)),
                        ],
                    )
                } else {
                    RawWord::atom(ATOM_UNDEFINED)
                }
            }
            "message_queue_len" => {
                flush_self_turn_signals(env, kctx, false);
                RawWord::small(env.mailbox.unread_len(*env.msg_head) as i64)
            }
            "messages" => {
                flush_self_turn_signals(env, kctx, false);
                let mut msgs = Vec::new();
                let mut cur = 0u32;
                while let Some(m) = env.mailbox.peek_at_cursor(*env.msg_head, &mut cur) {
                    msgs.push(m);
                    cur += 1;
                }
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(&msgs);
                let mut list = RawWord::nil();
                for i in (0..msgs.len()).rev() {
                    env.saved_words.push(list);
                    let m = env.saved_words[base + i];
                    let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                    list = alloc_cons_gc(env, m, prev);
                }
                env.saved_words.truncate(base);
                list
            }
            "trap_exit" => bool_word(*kctx.trap_exit),
            "priority_messages" => bool_word(env.cold_suspended.as_ref().is_some_and(|c| {
                !c.prio_links.is_empty()
                    || !c.prio_remote_links.is_empty()
                    || !c.prio_monitors.is_empty()
                    || c.active_aliases
                        .iter()
                        .any(|&r| r & ALIAS_PRIORITY_FLAG != 0)
            })),
            "links" => {
                let remote: Vec<dreamvm_core_actor::RemoteLink> = env
                    .cold_suspended
                    .as_ref()
                    .map(|c| c.remote_links.to_vec())
                    .unwrap_or_default();
                let mut list = RawWord::nil();
                for link in remote.into_iter().rev() {
                    env.saved_words.push(list);
                    let pid =
                        crate::beam_ops::alloc_external_pid_gc(env, link.slot, link.id_serial);
                    let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                    list = alloc_cons_gc(env, pid, tail);
                }
                for &lp in kctx.links.iter().rev() {
                    list = alloc_cons_gc(env, lp, list);
                }
                list
            }
            "current_stacktrace" if hibernated_without_stack(env) => RawWord::nil(),
            "current_stacktrace" => crate::beam_ops::build_current_stacktrace(env, pc),
            "group_leader" => group_leader_word(env, kctx.dir),
            "priority" => RawWord::atom(
                atoms.intern(
                    env.cold_suspended
                        .as_ref()
                        .map_or(dreamvm_core_actor::ProcessPriority::Normal, |c| c.priority)
                        .name(),
                ),
            ),
            "error_handler" => RawWord::atom(
                env.cold_suspended
                    .as_ref()
                    .and_then(|c| c.error_handler)
                    .unwrap_or_else(|| atoms.intern("error_handler")),
            ),
            "monitors" => process_info_monitors(env, kctx),
            "monitored_by" => {
                let mut list = RawWord::nil();
                for m in kctx.monitored_by {
                    if m.observer_pid.as_pid().is_some() || m.observer_pid.as_port().is_some() {
                        list = alloc_cons_gc(env, m.observer_pid, list);
                    }
                }
                list
            }
            "suspending" => process_info_suspending(env),
            "garbage_collection_info" => {
                let stack_words = env.stack_words();
                let values = crate::emulator_log::gc_info_values(env.heap, stack_words);
                let mut list = RawWord::nil();
                for (key, value) in crate::emulator_log::GC_INFO_KEYS
                    .into_iter()
                    .zip(values)
                    .rev()
                {
                    env.saved_words.push(list);
                    let pair = alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(atoms.intern(key)),
                            RawWord::small(value as i64),
                        ],
                    );
                    let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                    list = alloc_cons_gc(env, pair, tail);
                }
                list
            }
            "status" => RawWord::atom(atoms.intern(self_status)),
            "initial_call" => initial_call_word(env, kctx.dir, target, atoms),
            "backtrace" if is_sensitive(env) => alloc_binary_settled(env, b""),
            "backtrace" => {
                let top_view =
                    (!kctx.answering_for_rust_home).then_some(crate::backtrace::StackView {
                        module: env.module,
                        pc: pc as u32,
                        call_frames: env.call_frames,
                        saved_words: env.saved_words,
                    });
                let empty_frames: &[dreamvm_core_actor::ParkedActivation] = &[];
                let caller_frames = env
                    .cold_suspended
                    .as_deref()
                    .map_or(empty_frames, |c| &c.caller_frames);
                let dump = crate::backtrace::render_backtrace_with_caller_frames(
                    top_view.as_ref(),
                    caller_frames,
                    env.code_server,
                    env.heap,
                    atoms,
                );
                alloc_binary_settled(env, dump.as_bytes())
            }
            "memory" => {
                // Scratch roots (`saved_words`) belong to the query being answered, not to
                // the process, so they are not part of its memory.
                let words = env.heap.young.len() + env.heap.old.len();
                let rust_bytes = kctx
                    .dir
                    .slot_for_pid(target)
                    .map_or(0, |s| s.native_rust_heap_bytes());
                RawWord::small((words * 8 + rust_bytes) as i64)
            }
            "min_heap_size" => RawWord::small(
                env.cold_suspended
                    .as_ref()
                    .map_or(233i64, |c| c.min_heap_size as i64),
            ),
            "min_bin_vheap_size" => RawWord::small(
                env.cold_suspended
                    .as_ref()
                    .map_or(46_422i64, |c| c.min_bin_vheap_size as i64),
            ),
            _ => return None,
        }
    } else {
        let slot = kctx.dir.slot_for_pid(target)?;
        match key_str {
            "parent" => slot.parent_pid().unwrap_or(RawWord::atom(ATOM_UNDEFINED)),
            "initial_call" => initial_call_word(env, kctx.dir, target, atoms),
            "current_function" => match slot.current_mfa() {
                None => RawWord::atom(ATOM_UNDEFINED),
                Some((m, f, ar)) => alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(m),
                        RawWord::atom(f),
                        RawWord::small(i64::from(ar)),
                    ],
                ),
            },
            "total_heap_size" | "heap_size" => {
                RawWord::small(slot.total_heap_words.load(Ordering::Acquire) as i64)
            }
            "memory" => {
                let vm_bytes = slot.total_heap_words.load(Ordering::Acquire) * 8;
                let rust_bytes = slot.native_rust_heap_bytes() as u64;
                RawWord::small(vm_bytes.saturating_add(rust_bytes) as i64)
            }
            "garbage_collection" => {
                let entries = [
                    (atoms.intern("min_bin_vheap_size"), 46_422),
                    (atoms.intern("min_heap_size"), 233),
                    (atoms.intern("fullsweep_after"), 65_535),
                    (
                        atoms.intern("minor_gcs"),
                        slot.minor_gc_count.load(Ordering::Acquire) as i64,
                    ),
                ];
                let max_heap = MaxHeapSize::unpack(slot.max_heap_packed.load(Ordering::Acquire));
                gc_settings_list(env, atoms, max_heap, &entries)
            }
            "max_heap_size" => {
                let max_heap = MaxHeapSize::unpack(slot.max_heap_packed.load(Ordering::Acquire));
                crate::beam_ops::alloc_max_heap_size_map(env, atoms, max_heap)
            }
            "message_queue_data" => {
                message_queue_data_atom(atoms, slot.is_off_heap_message_queue())
            }
            "message_queue_len" => {
                RawWord::small(i64::from(slot.msg_queue_len.load(Ordering::Acquire)))
            }
            "trap_exit" => bool_word((slot.proc_flags_bits.load(Ordering::Acquire) & 1) != 0),
            "priority_messages" => bool_word(
                (slot.proc_flags_bits.load(Ordering::Acquire)
                    & dreamvm_core_actor::PROC_FLAG_PRIORITY_MESSAGES)
                    != 0,
            ),
            "status" => {
                let bits = slot.proc_flags_bits.load(Ordering::Acquire);
                let status = if (bits & dreamvm_core_actor::PROC_FLAG_SUSPENDED) != 0 {
                    "suspended"
                } else if (bits & 2) != 0 {
                    "waiting"
                } else {
                    "runnable"
                };
                RawWord::atom(atoms.intern(status))
            }
            "group_leader" => kctx
                .dir
                .whereis_name(atoms.intern("user"))
                .or_else(|| kctx.dir.whereis_name(atoms.intern("init")))
                .unwrap_or(target),
            // The answering process owns these fields. Use the defaults when it cannot reply.
            "priority" => RawWord::atom(atoms.intern("normal")),
            "error_handler" => RawWord::atom(atoms.intern("error_handler")),
            "monitors" => {
                let held = slot.held_monitors(target);
                format_monitors_list(env, kctx, &held)
            }
            "monitored_by" => slot
                .monitor_observers(target)
                .into_iter()
                .fold(RawWord::nil(), |list, obs| alloc_cons_gc(env, obs, list)),
            "links" | "messages" | "binary" | "suspending" => RawWord::nil(),
            "backtrace" => crate::beam_ops::alloc_binary_gc(env, b"").unwrap_or(RawWord::nil()),
            "dictionary" => RawWord::nil(),
            "current_stacktrace" => RawWord::nil(),
            "reductions" | "stack_size" => RawWord::small(0),
            "min_heap_size" => RawWord::small(233),
            "min_bin_vheap_size" => RawWord::small(46_422),
            _ => return None,
        }
    };
    Some(alloc_tuple_gc(env, &[RawWord::atom(key_atom), val_w]))
}

/// The tracers a child the running process spawns now starts with: each
/// session's `new_processes` default, replaced by what the parent passes on for
/// that session (`erl_create_process`).
fn spawn_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &PidSlotDirectory,
    linked: bool,
) -> Vec<dreamvm_core_actor::InheritedTracer> {
    let mut trace =
        if dir.monitor_flags.get() & dreamvm_core_actor::trace_registry::NEW_PROCS_TRACED != 0 {
            let defaults = dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .new_procs
                .clone();
            defaults
                .into_iter()
                .filter(|t| {
                    dreamvm_core_actor::trace_registry::is_module_tracer(t.tracer)
                        || dir.is_alive_or_open(t.tracer)
                })
                .collect()
        } else {
            Vec::new()
        };
    if let Some(cold) = env.cold_suspended.as_deref_mut() {
        for t in dreamvm_core_actor::take_spawn_trace(cold, linked) {
            trace.retain(|d| d.session != t.session);
            trace.push(t);
        }
    }
    trace
}

/// Queues `{'DOWN', Ref, Kind, {Name, Node}, noproc}` for a monitor whose name
/// resolved to nothing of that kind (`monitor_2` in bif.c), returning `Ref`. A
/// `priority` monitor's DOWN goes to the priority section of the mailbox.
fn enqueue_named_noproc_down(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    mon_ref_id: u64,
    down_tag: RawWord,
    kind: u32,
    name: u32,
    priority: bool,
) -> RawWord {
    let node_atom = match kctx.dir.local_node_atom() {
        0 => env
            .atoms
            .map_or(ATOM_UNDEFINED, |a| a.intern("nonode@nohost")),
        node => node,
    };
    // `down_tag` may be a heap term (`{tag, Tag}`), so it stays rooted across both
    // allocations.
    env.saved_words.push(down_tag);
    let name_obj = alloc_tuple_gc(env, &[RawWord::atom(name), RawWord::atom(node_atom)]);
    let down_tag = env.saved_words.pop().unwrap_or(down_tag);
    let noproc = kctx.dir.atom_noproc;
    enqueue_immediate_down(env, mon_ref_id, down_tag, kind, name_obj, noproc, priority)
}

/// Queues `{Tag, Ref, Kind, Object, Reason}` for a monitor that fires as it is
/// created, and returns `Ref`.
fn enqueue_immediate_down(
    env: &mut InterpTurnEnv<'_, '_>,
    mon_ref_id: u64,
    down_tag: RawWord,
    kind: u32,
    object: RawWord,
    reason: u32,
    priority: bool,
) -> RawWord {
    env.saved_words.push(down_tag);
    let name_obj = object;
    env.saved_words.push(name_obj);
    if env.heap.young_top + 8 > env.heap.young.len() {
        gc_turn_roots(env, None, 8);
    }
    let name_obj = env.saved_words.pop().unwrap_or(name_obj);
    let down_tag = env.saved_words.pop().unwrap_or(down_tag);
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::local_ref_header();
    env.heap.young[top + 1] = RawWord(mon_ref_id);
    let ref_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    env.heap.young[top + 2] = RawWord::tuple_header(5);
    env.heap.young[top + 3] = down_tag;
    env.heap.young[top + 4] = ref_w;
    env.heap.young[top + 5] = RawWord::atom(kind);
    env.heap.young[top + 6] = name_obj;
    env.heap.young[top + 7] = RawWord::atom(reason);
    env.heap.young_top = top + 8;
    let down = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top + 2);
    if priority {
        env.mailbox
            .push_priority(*env.msg_head, env.save_cursor, down);
    } else {
        env.mailbox.push_back(down);
    }
    ref_w
}

/// Whether `process_info(_, monitors)` lists `monitor`: socket monitors are not.
fn is_listed_monitor(monitor: &OriginMonitor) -> bool {
    monitor.target.as_pid().is_some()
        || monitor.target.as_port().is_some()
        || monitor.target == RawWord::NIL
}

/// Publishes `actor`'s monitors in its slot for `process_info/2` from others.
fn publish_monitors(slot: &dreamvm_core_actor::kernel::PidSlot, actor: &Actor) {
    let held = actor
        .exec
        .cold_suspended
        .iter()
        .flat_map(|cold| cold.outbound_monitors.iter())
        .filter(|monitor| is_listed_monitor(monitor))
        .copied();
    let observers = actor
        .exec
        .monitors
        .iter()
        .map(|monitor| monitor.observer_pid)
        .filter(|observer| observer.as_pid().is_some() || observer.as_port().is_some());
    slot.publish_monitors(actor.hot.pid, held, observers);
}

/// `process_info(_, monitors)`: `{process | port, Id}` for each monitor this process
/// holds, or `{process | port, {Name, Node}}` for one created by registered name
/// (`ERTS_PI_IX_MONITORS` in erl_bif_info.c), newest first. A remote monitor lists
/// its remote pid or `{Name, Node}`. Socket monitors are not listed.
/// The `suspending` item: `[{Suspendee, ActiveCount, OutstandingCount}]` for each process this
/// one holds suspended (`erl_bif_info.c`). A hold is counted as soon as it is requested and
/// is outstanding until the suspendee has applied it, which it reports back.
fn process_info_suspending(env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
    let held: Vec<(RawWord, u32)> = env
        .cold_suspended
        .as_ref()
        .map(|c| c.suspendees.to_vec())
        .unwrap_or_default();
    let mut list = RawWord::nil();
    for (suspendee, hold) in held.into_iter().rev() {
        let count = RawWord::small(i64::from(hold & !SUSPEND_HOLD_ACTIVE));
        let (active, outstanding) = if hold & SUSPEND_HOLD_ACTIVE != 0 {
            (count, RawWord::small(0))
        } else {
            (RawWord::small(0), count)
        };
        env.saved_words.push(list);
        let entry = alloc_tuple_gc(env, &[suspendee, active, outstanding]);
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, entry, tail);
    }
    list
}

fn process_info_monitors(env: &mut InterpTurnEnv<'_, '_>, kctx: &KernelTurnCtx<'_>) -> RawWord {
    let held: Vec<OriginMonitor> = env
        .cold_suspended
        .as_ref()
        .map(|c| {
            c.outbound_monitors
                .iter()
                .filter(|m| is_listed_monitor(m))
                .copied()
                .collect()
        })
        .unwrap_or_default();
    format_monitors_list(env, kctx, &held)
}

fn format_monitors_list(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    held: &[OriginMonitor],
) -> RawWord {
    let port_atom = RawWord::atom(ATOM_PORT);
    let mut list = RawWord::nil();
    for &m in held {
        if unpack_socket_mon_sentinel(m.target).is_some() {
            continue;
        }
        let kind = if m.target.as_port().is_some() {
            port_atom
        } else {
            RawWord::atom(ATOM_PROCESS)
        };
        // Each allocation may collect; keep the list built so far rooted.
        if m.target == RawWord::NIL {
            let Some(remote) = kctx
                .dir
                .subsystems()
                .and_then(|s| s.dist_remote_monitor_target(m.monitor_ref))
            else {
                continue;
            };
            env.saved_words.push(list);
            let id = remote.materialize_into(env.heap);
            let entry = alloc_tuple_gc(env, &[RawWord::atom(ATOM_PROCESS), id]);
            let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
            list = alloc_cons_gc(env, entry, tail);
            continue;
        }
        env.saved_words.push(list);
        let id = if m.name == 0 {
            m.target
        } else {
            alloc_tuple_gc(
                env,
                &[
                    RawWord::atom(m.name),
                    RawWord::atom(kctx.dir.local_node_atom()),
                ],
            )
        };
        let entry = alloc_tuple_gc(env, &[kind, id]);
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, entry, tail);
    }
    list
}

/// Whether the process waits in `erlang:hibernate/3`, which discarded its stack.
fn hibernated_without_stack(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|c| c.hibernated == Some(Hibernation::DiscardStack))
}

/// Bounded `<= 256`-cons walk matching OTP 29.1.2 `hibernate_3` (`bif.c`):
/// - Proper list of `0..=256` elements (`MAX_ARG + 1`): `Ok(args)`
/// - `257+` proper elements OR `256` cons cells ending in a non-nil tail: `Err(true)` (`system_limit`)
/// - `< 256` cons cells ending in a non-nil tail (or non-list): `Err(false)` (`badarg`)
fn unpack_hibernate_args(heap: &RegionOwner, list: RawWord) -> Result<Vec<RawWord>, bool> {
    if list.is_nil() {
        return Ok(Vec::new());
    }
    if list.tag() != TAG_CONS {
        return Err(false);
    }
    let limit = MAX_ARG + 1;
    heap.with_turn_read(list, |read, _| {
        let mut out = Vec::with_capacity(16);
        let mut cur = list;
        while cur.tag() == TAG_CONS {
            if out.len() >= limit {
                return Some(Err(true));
            }
            let (h, t) = read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
            out.push(h.raw());
            cur = t.raw();
        }
        if cur.is_nil() {
            Some(Ok(out))
        } else if out.len() >= limit {
            Some(Err(true))
        } else {
            Some(Err(false))
        }
    })
    .flatten()
    .unwrap_or(Err(false))
}

fn eval_hibernate<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let (r0, r1, r2) = (env.regs[0], env.regs[1], env.regs[2]);
    let raise_hib_err = |env: &mut InterpTurnEnv<'_, 'code>,
                         reds: &mut u32,
                         is_system_limit: bool|
     -> Result<RawWord, Result<usize, TurnOutcome>> {
        *reds = reds.saturating_sub(1);
        let reason = if is_system_limit {
            RawWord::atom(env.atoms.map_or(ATOM_BADARG, |a| a.intern("system_limit")))
        } else {
            RawWord::atom(ATOM_BADARG)
        };
        let hibernate = env.atoms.map_or(ATOM_UNDEFINED, |a| a.intern("hibernate"));
        Err(crate::beam_ops::raise_bif_error_with_frame(
            env,
            pc,
            *reds,
            reason,
            dreamvm_core_word::ATOM_ERLANG,
            hibernate,
            &[r0, r1, r2],
            Some("erl_erts_errors"),
        ))
    };
    let (Some(m_atom), Some(f_atom)) = (r0.as_atom(), r1.as_atom()) else {
        return raise_hib_err(env, reds, false);
    };
    let args = match unpack_hibernate_args(env.heap, r2) {
        Ok(args) => args,
        Err(is_system_limit) => return raise_hib_err(env, reds, is_system_limit),
    };
    let resolve = |m: u32, f: u32, arity: usize| -> Option<(u32, &'code CodeModule, u32)> {
        let arity = u8::try_from(arity).ok()?;
        if let Some(cs) = env.code_server {
            cs.resolve_export(m, f, arity)
                .and_then(|(mid, epc)| cs.get_by_id(mid).map(|module| (mid, module, epc)))
        } else if m == env.module.name_atom {
            env.module
                .find_export(f, arity)
                .map(|epc| (*env.active_mod_id, env.module, epc))
        } else {
            None
        }
    };
    // A BIF has no code to resume in: the process wakes in `erlang:apply/3`,
    // which calls it, as OTP wakes straight into the BIF. Missing or unloaded
    // modules also wake in `erlang:apply/3` (never autoloading pre-sleep!).
    let is_bif = env.atoms.is_some_and(|a| {
        u8::try_from(args.len()).is_ok_and(|n| crate::beam_ops::is_bif_export(a, m_atom, f_atom, n))
    });
    let mut resolved = if is_bif {
        None
    } else {
        resolve(m_atom, f_atom, args.len())
    };
    let mut args = args;
    if resolved.is_none() {
        // OTP resumes a hibernated process with `erlang:apply(M, F, Args)`
        // (`beam_run_process`), so an unloaded or missing function autoloads or raises
        // `undef` only once a message wakes the process.
        let apply = env.atoms.map(|a| a.intern("apply"));
        resolved = apply.and_then(|apply| resolve(dreamvm_core_word::ATOM_ERLANG, apply, 3));
        if resolved.is_some() {
            args = vec![r0, r1, r2];
        }
    }
    let Some((target_mod_id, target_mod, entry_pc)) = resolved else {
        *reds = reds.saturating_sub(1);
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_UNDEF),
        ));
    };

    // Discard any outer cross-language activations (`caller_frames`) and in-flight
    // `call_waits` on this owning scheduler OS thread BEFORE compacting the heap!
    if let Some(cold) = env.cold_suspended.as_deref_mut() {
        let abandoned_waits =
            core::mem::replace(&mut cold.call_waits, Vec::new_in(OriginAlloc::new()));
        for entry in abandoned_waits {
            if entry.timer_token.is_some() {
                let _ = env.timer_wheel.cancel(entry.timer_token);
            }
            cold.active_aliases.retain(|&r| r != entry.alias_ref);
            if let Some(pos) = cold
                .outbound_monitors
                .iter()
                .position(|m| m.monitor_ref == entry.mon_ref)
            {
                let _ = cold.outbound_monitors.swap_remove(pos);
                cold.flushed_monitors.insert(entry.mon_ref);
                cold.prio_monitors.retain(|&r| r != entry.mon_ref);
                kctx.events.push(KernelTurnEvent::Demonitor {
                    target: entry.target_pid,
                    monitor_ref: entry.mon_ref,
                });
            }
        }
        let mut abandoned_frames =
            core::mem::replace(&mut cold.caller_frames, Vec::new_in(OriginAlloc::new()));
        for act in &mut abandoned_frames {
            if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                match &mut n.native {
                    ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(env.timer_wheel),
                    ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(env.timer_wheel),
                    ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                    _ => {}
                }
            }
        }
        let origin_slot = kctx
            .dir
            .slot_for_pid(env.self_pid)
            .map_or(0, |s| s.native_origin_slot());
        crate::polyglot::drop_contained(origin_slot, abandoned_frames);
        if let Some(cs) = env.code_server {
            let _ = crate::trace_ops::settle_and_park_profile_on_enter_native(
                cold,
                env.heap,
                cs,
                env.self_pid,
            );
        }
        cold.return_trace_frames.clear();
        cold.call_time_cursors.clear();
        cold.call_memory_cursors.clear();
        cold.active_wake_pending = false;
        cold.parked_dirty_snapshot = None;
    }
    *kctx.gates &= !gate_bits::SUSPENDED_CONT;

    *reds = reds.saturating_sub(1);
    env.reserve_x_regs(args.len());
    env.regs[..args.len()].copy_from_slice(&args);
    env.clear_x_regs_from(args.len());
    env.call_frames.clear();
    env.catch_frames.clear();
    env.saved_words.clear();
    crate::beam_ops::compact_turn_env_slack(env);
    *env.young_stack_watermark = 0;
    *env.save_cursor = 0;

    gc_turn_roots_full(env, 0, true);
    if exceeds_max_heap_kill(env) {
        *env.pc = pc as u32;
        *env.reductions_left = *reds;
        return Err(Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED)));
    }
    let cold = ensure_cold_state(env.cold_suspended);
    cold.hibernated = Some(Hibernation::DiscardStack);
    cold.woke_into_bif = is_bif;
    env.enter_module(target_mod);
    *env.active_mod_id = target_mod_id;
    *env.pc = entry_pc;
    *env.reductions_left = *reds;
    Err(Err(TurnOutcome::WAITING_RECV))
}

fn is_callable_fun(heap: &RegionOwner, w: RawWord) -> bool {
    if w.tag() != TAG_BOXED {
        return false;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let hdr = s.get(w.ptr_index())?.0;
        Some((hdr & HDR_SUBTAG_MASK) == HDR_CLOSURE)
    })
    .flatten()
    .unwrap_or(false)
}

fn is_spawn_fun_or_mf(heap: &RegionOwner, w: RawWord) -> bool {
    is_callable_fun(heap, w)
        || (w.tag() == TAG_TUPLE
            && heap
                .with_turn_read(w, |read, tuple| {
                    (read.tuple_arity(tuple) == Some(2))
                        && read
                            .tuple_element_1based(tuple, 1)
                            .is_some_and(|m| m.as_atom().is_some())
                        && read
                            .tuple_element_1based(tuple, 2)
                            .is_some_and(|f| f.as_atom().is_some())
                })
                .unwrap_or(false))
}

/// Whether the external pid, port or reference `w` names this node: one of an
/// earlier incarnation.
fn external_names_this_node(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    w: RawWord,
) -> bool {
    if w.tag() != TAG_BOXED {
        return false;
    }
    let hdr = env
        .heap
        .with_turn_read(w, |read, _| {
            read.space_slice(w.0).get(w.ptr_index()).map(|h| h.0)
        })
        .flatten();
    let Some(hdr) = hdr.filter(|h| h & HDR_SUBTAG_MASK == dreamvm_core_word::HDR_EXTERNAL_ID)
    else {
        return false;
    };
    let payload = RawWord::header_payload(hdr) as u64;
    let slot = if dreamvm_core_word::HeaderWord(hdr).flags() & 0b11
        == dreamvm_core_heap::etf_wire::EXT_KIND_REF
    {
        payload & dreamvm_core_heap::etf_wire::EXT_REF_NODE_SLOT_MASK
    } else {
        payload
    } as u32;
    let (Some(cs), Some(atoms)) = (env.code_server, env.atoms) else {
        return false;
    };
    let local = kctx.dir.local_node_atom();
    let local_name = if local == 0 {
        "nonode@nohost".to_owned()
    } else {
        atoms.resolve(local).unwrap_or_default()
    };
    cs.nodes
        .resolve(dreamvm_core_word::NodeSlot(slot))
        .is_some_and(|(name, _)| name == local_name)
}

/// Whether `w` is a reference of this node that `read_local_ref_id` does not read:
/// a magic reference (a cold handle), or an external reference naming this node.
fn is_unmonitored_local_ref(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    w: RawWord,
) -> bool {
    if w.tag() != TAG_BOXED {
        return false;
    }
    let hdr = env
        .heap
        .with_turn_read(w, |read, _| {
            read.space_slice(w.0).get(w.ptr_index()).map(|h| h.0)
        })
        .flatten();
    let Some(hdr) = hdr else {
        return false;
    };
    match hdr & HDR_SUBTAG_MASK {
        dreamvm_core_word::HDR_LOCAL_REF | dreamvm_core_word::HDR_COLD_HANDLE => true,
        dreamvm_core_word::HDR_EXTERNAL_ID => {
            dreamvm_core_word::HeaderWord(hdr).flags() & 0b11
                == dreamvm_core_heap::etf_wire::EXT_KIND_REF
                && external_names_this_node(env, kctx, w)
        }
        _ => false,
    }
}

fn flush_down_in_turn_env(env: &mut InterpTurnEnv<'_, '_>, mon_ref: RawWord) -> bool {
    if !env.mailbox.has_unread(*env.msg_head) {
        return false;
    }
    let start = *env.msg_head as usize;
    for abs_idx in start..env.mailbox.entries.len() {
        let msg = env.mailbox.entries[abs_idx];
        if msg.tag() != TAG_TUPLE {
            continue;
        }
        let matches = env
            .heap
            .with_turn_read(msg, |read, bw| {
                // `{_, Ref, _, _, _}`, as `erts_internal:flush_monitor_messages/3`
                // matches, so a `{tag, UserTag}` monitor's message goes too.
                if read.tuple_arity(bw)? != 5 {
                    return Some(false);
                }
                let ref_w = read.tuple_element_1based(bw, 2)?.raw();
                let atoms_ref = env.atoms;
                Some(dreamvm_core_heap::compare::beam_eq_exact(
                    *read, atoms_ref, ref_w, mon_ref,
                ))
            })
            .flatten()
            .unwrap_or(false);
        if matches {
            let mut cur = (abs_idx - start) as u32;
            env.mailbox.remove_at_cursor(env.msg_head, &mut cur);
            return true;
        }
    }
    false
}

/// The fun of a `spawn(Fun)`, copied onto the heap its child will run on.
struct SpawnedFun {
    heap: RegionOwner,
    word: RawWord,
    closure: Option<SpawnedClosure>,
}

/// A closure's header flags, its packed identity word and its captured terms.
struct SpawnedClosure {
    flags: u8,
    packed: u64,
    env: Vec<RawWord>,
}

impl SpawnedFun {
    /// The `(module, function, arity)` of an external fun.
    fn external(&self) -> Option<(u32, u32, i64)> {
        let closure = self.closure.as_ref()?;
        if (closure.flags & CLOSURE_FLAG_EXT_FUN) == 0 {
            return None;
        }
        let arity = closure.env.first()?.as_small()?;
        Some(((closure.packed >> 32) as u32, closure.packed as u32, arity))
    }
}

// ============================================================================
// Per-Scheduler `SchedulerShard` (Execution Engine)
// ============================================================================

/// Final exit outcome captured when `result_recorder` is enabled.
#[derive(Clone, Debug)]
pub struct CompletedActorRecord {
    pub normal_return: Option<DetachedTerm>,
    pub uncaught_exception: Option<(u32, DetachedTerm)>,
    pub exit_reason: DetachedTerm,
    pub total_reds: u64,
}

#[derive(Debug)]
struct StoredCompletion {
    record: CompletedActorRecord,
    waiter_ready: bool,
}

/// Exit records of the processes a host asked to observe.
///
/// Only pids registered with [`Self::watch`] before they exit are recorded: the host
/// spawn APIs and `-on_load` owners register theirs. A long-running VM therefore does
/// not keep one record for every process that ever exited.
#[derive(Debug, Default)]
pub struct CompletedRecords {
    watched: HashSet<u64>,
    done: HashMap<u64, StoredCompletion>,
}

impl CompletedRecords {
    /// Records `pid`'s exit when it happens.
    /// Returns whether this call started the watch: `false` when `pid` was already
    /// watched or has already completed, so the earlier interest keeps its record.
    pub fn watch(&mut self, pid: RawWord) -> bool {
        !self.done.contains_key(&pid.0) && self.watched.insert(pid.0)
    }

    /// Whether the host observes `pid`'s exit.
    #[must_use]
    pub fn is_watched(&self, pid: RawWord) -> bool {
        self.watched.contains(&pid.0)
    }

    /// Keeps `record` if `pid` is watched, else hands it back so the caller can
    /// drop it after releasing the lock: dropping a reason can release a resource
    /// whose destructor reads these records.
    #[must_use]
    fn record(
        &mut self,
        pid: RawWord,
        record: CompletedActorRecord,
        waiter_ready: bool,
    ) -> Option<CompletedActorRecord> {
        if self.watched.remove(&pid.0) {
            self.done.insert(
                pid.0,
                StoredCompletion {
                    record,
                    waiter_ready,
                },
            );
            None
        } else {
            Some(record)
        }
    }

    /// Marks `pid`'s stored completion record ready for external waiters once
    /// post-exit subsystem hooks have finished.
    fn mark_waiter_ready(&mut self, pid: RawWord) -> bool {
        if let Some(entry) = self.done.get_mut(&pid.0) {
            entry.waiter_ready = true;
            true
        } else {
            false
        }
    }

    /// Whether `pid` has a completion record whose exit hooks have finished.
    #[must_use]
    pub fn is_waiter_ready(&self, pid: RawWord) -> bool {
        self.done.get(&pid.0).is_some_and(|e| e.waiter_ready)
    }

    #[must_use]
    pub fn get(&self, pid: RawWord) -> Option<&CompletedActorRecord> {
        self.done.get(&pid.0).map(|e| &e.record)
    }

    /// Removes and returns `pid`'s record once exited.
    pub fn take(&mut self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.done.remove(&pid.0).map(|e| e.record)
    }

    /// Stops watching `pid` and hands back any completed record it already
    /// produced, for the caller to drop after releasing the lock.
    #[must_use]
    pub fn discard(&mut self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.watched.remove(&pid.0);
        self.done.remove(&pid.0).map(|e| e.record)
    }

    /// Removes every completed record, for the caller to drop after releasing
    /// the lock.
    #[must_use]
    pub fn clear(&mut self) -> HashMap<u64, CompletedActorRecord> {
        core::mem::take(&mut self.done)
            .into_iter()
            .map(|(k, v)| (k, v.record))
            .collect()
    }
}

pub type SharedCompletedRecords = Arc<Mutex<CompletedRecords>>;

pub type CustomBeamFn<'a> = dyn FnMut(
        &mut Actor,
        &CodeServer,
        &AtomTable,
        &PidSlotDirectory,
        &mut XRegFile,
        &mut [f64; NUM_F_REGS],
        &mut LocalTimerWheel,
        &mut Vec<OutboundMsg>,
        &mut Vec<KernelTurnEvent>,
        &mut Option<DetachedTerm>,
        usize,
        usize,
    ) -> TurnOutcome
    + 'a;

pub type CustomBeamRunner = Box<
    dyn FnMut(
            &mut Actor,
            &CodeServer,
            &AtomTable,
            &PidSlotDirectory,
            &mut XRegFile,
            &mut [f64; NUM_F_REGS],
            &mut LocalTimerWheel,
            &mut Vec<OutboundMsg>,
            &mut Vec<KernelTurnEvent>,
            &mut Option<DetachedTerm>,
            usize,
            usize,
        ) -> TurnOutcome
        + Send,
>;

pub type CustomBeamFactory = Arc<dyn Fn() -> CustomBeamRunner + Send + Sync>;

/// A pool scheduler's subscription to the pool's published `CodeServer`.
struct CodePublication {
    coord: Arc<CodeCoordinator>,
    /// The version `SchedulerShard::code_server` holds.
    seen: u64,
}

pub struct SchedulerShard {
    pub sched_id: u16,
    pub dir: Arc<PidSlotDirectory>,
    pub code_server: Arc<CodeServer>,
    /// Set for a pool scheduler, whose `code_server` follows the pool's publication.
    code_publication: Option<CodePublication>,
    pub atoms: Arc<AtomTable>,
    pub flight_ring: Arc<FlightRing>,
    pub local_flight_ring: Arc<FlightRing>,
    flight_seq: u64,
    flight_turn_counter: u32,
    cached_now_ns: u64,
    /// Scheduler-local non-atomic BIF sampling tick (`tick = tick.wrapping_sub(1)`, `1-in-4096`).
    pub bif_sample_tick: u32,
    /// Elapsed monotonic nanoseconds of the last completed turn on `RealDriver` (`0` on `SimDriver`).
    pub last_turn_elapsed_ns: u64,
    pub default_gates: Arc<AtomicU32>,
    pub slots: dreamvm_core_actor::PagedActorSlots,
    slot_arcs: Vec<Option<Arc<dreamvm_core_actor::kernel::PidSlot>>>,
    slot_active_pos: Vec<u32>,
    pub active_slot_indices: Vec<u32>,
    pub run_queue: VecDeque<u32>,
    /// This scheduler's copy of the `system_profile/2` settings, delivered through its
    /// control queue so emit sites read it without synchronization.
    profile: Option<dreamvm_core_actor::trace_registry::SystemProfileSpec>,
    /// Runnable processes bound to this scheduler while it is offline.
    offline_bound: Vec<u32>,
    /// Round-robin cursor for evacuating unbound runnable processes onto online schedulers.
    rr_evacuate: u32,
    /// Indices here held by processes another scheduler's pid names, which
    /// `process_flag(scheduler, N)` moved here, with the generation each index's
    /// next pid takes when it is free again.
    guests: HashMap<u32, u16>,
    pub timer_wheel: LocalTimerWheel,
    pub default_young_cap: usize,
    pub default_old_cap: usize,
    xregs: XRegFile,
    fregs: [f64; NUM_F_REGS],
    outbox: Vec<OutboundMsg>,
    turn_events: Vec<KernelTurnEvent>,
    expired_timers: Vec<dreamvm_core_actor::ExpiredTimer>,
    on_load_waiters: Vec<(u32, u32)>,
    autoload_waiters: Vec<(u32, u32)>,
    load_binary_waiters: Vec<(u32, u32)>,
    deferred_spawns: Vec<(u32, PendingSpawn)>,
    in_progress_slot: Option<u32>,
    last_swept_lit_version: u64,
    pub halt_status: Option<i32>,
    pub terminated_count: u64,
    drain_signals: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    drain_spawns: Vec<PendingSpawn, OriginAlloc<Processes>>,
    drain_dirty: Vec<u32, OriginAlloc<Processes>>,
    results: Option<SharedCompletedRecords>,
    done_pair: Option<Arc<(Mutex<()>, Condvar)>>,
}

impl SchedulerShard {
    pub fn new(
        sched_id: u16,
        now_ms: u64,
        dir: Arc<PidSlotDirectory>,
        code_server: Arc<CodeServer>,
        atoms: Arc<AtomTable>,
        results: Option<SharedCompletedRecords>,
    ) -> Self {
        Self::with_observability(
            sched_id,
            now_ms,
            dir,
            code_server,
            atoms,
            Arc::new(FlightRing::with_capacity_pow2(256)),
            Arc::new(AtomicU32::new(0)),
            results,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_observability(
        sched_id: u16,
        now_ms: u64,
        dir: Arc<PidSlotDirectory>,
        code_server: Arc<CodeServer>,
        atoms: Arc<AtomTable>,
        flight_ring: Arc<FlightRing>,
        default_gates: Arc<AtomicU32>,
        results: Option<SharedCompletedRecords>,
    ) -> Self {
        let slots = dreamvm_core_actor::PagedActorSlots::new();
        let slot_arcs = Vec::new();
        let slot_active_pos = Vec::new();
        atoms.attach_fun_table(Arc::clone(&code_server.fun_identities));
        code_server
            .schedulers
            .store(dir.num_schedulers(), Ordering::Release);
        let mut timer_wheel = LocalTimerWheel::new(now_ms);
        if dir.is_real_time_clock()
            && let Some(origin) = dir.real_time_origin()
        {
            timer_wheel.set_origin(origin);
        }
        let local_flight_ring = dir
            .shard_flight_rings
            .get(sched_id as usize)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&flight_ring));
        Self {
            sched_id,
            dir,
            code_server,
            code_publication: None,
            atoms,
            flight_ring,
            local_flight_ring,
            flight_seq: 1,
            flight_turn_counter: 0,
            cached_now_ns: now_ms.saturating_mul(1_000_000).max(1),
            bif_sample_tick: 0,
            last_turn_elapsed_ns: 0,
            default_gates,
            slots,
            slot_arcs,
            slot_active_pos,
            active_slot_indices: Vec::with_capacity(64),
            run_queue: VecDeque::with_capacity(64),
            profile: None,
            offline_bound: Vec::new(),
            rr_evacuate: 0,
            guests: HashMap::new(),
            timer_wheel,
            default_young_cap: 32,
            default_old_cap: 0,
            xregs: XRegFile::new(),
            fregs: [0.0; NUM_F_REGS],
            outbox: Vec::new(),
            turn_events: Vec::new(),
            expired_timers: Vec::new(),
            on_load_waiters: Vec::new(),
            autoload_waiters: Vec::new(),
            load_binary_waiters: Vec::new(),
            deferred_spawns: Vec::new(),
            in_progress_slot: None,
            last_swept_lit_version: 0,
            halt_status: None,
            terminated_count: 0,
            drain_signals: Vec::new_in(OriginAlloc::new()),
            drain_spawns: Vec::new_in(OriginAlloc::new()),
            drain_dirty: Vec::new_in(OriginAlloc::new()),
            results,
            done_pair: None,
        }
    }

    #[inline]
    pub fn has_pending_inbox_work(&self) -> bool {
        let shard_dir = &self.dir.shards[self.sched_id as usize];
        shard_dir.has_pending_spawns() || shard_dir.has_pending_dirty_signals()
    }

    #[inline]
    pub fn has_pending_outbox(&self) -> bool {
        !self.outbox.is_empty()
    }

    #[inline]
    pub fn has_work(&self) -> bool {
        !self.run_queue.is_empty() || self.has_pending_inbox_work()
    }

    pub fn drain_spawns_and_signals(&mut self) {
        self.drain_pending_spawns();
        self.drain_all_signals();
        if self.is_offline() {
            self.evacuate_offline_run_queue();
        } else if !self.offline_bound.is_empty() {
            self.run_queue.extend(self.offline_bound.drain(..));
        }
        self.sweep_idle_literal_snapshots();
    }

    /// Moves parked `WaitingRecv` / `WaitingTimer` processes on this shard to the
    /// pool's latest published literal snapshot when no active literal release is in
    /// progress, so long-lived idle processes do not retain superseded pool copies
    /// across lazy module loads or completed purges. Parked BEAM heaps follow the
    /// same completed-copy invariant as normal dispatch; non-BEAM heaps still require
    /// `!lit.needs_release_check()`.
    pub fn sweep_idle_literal_snapshots(&mut self) {
        if self.in_progress_slot.is_some() {
            return;
        }
        let pool = self.code_server.literal_pool();
        let pub_ver = pool.published_version();
        if pub_ver <= self.last_swept_lit_version {
            return;
        }
        let latest = pool.snapshot();
        self.last_swept_lit_version = latest.version();
        if latest.needs_release_check() || self.active_slot_indices.is_empty() {
            return;
        }
        for &slot_idx in &self.active_slot_indices {
            let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) else {
                continue;
            };
            if !matches!(
                actor.hot.status,
                ActorStatus::WaitingRecv | ActorStatus::WaitingTimer
            ) {
                continue;
            }
            if actor
                .exec
                .cold_suspended
                .as_deref()
                .is_some_and(|c| c.parked_on_internal_wait || c.parked_on_dirty_nif)
            {
                continue;
            }
            let lit = &actor.exec.heap.lit;
            if lit.is_of(pool)
                && (matches!(actor.exec.home, ExecutionHome::Beam(_)) || !lit.needs_release_check())
            {
                actor.exec.heap.adopt_literals(&latest);
            }
        }
    }

    /// Scheduler-1 is never offline: `erlang:system_flag(schedulers_online, N)` needs
    /// `N >= 1`.
    #[inline]
    fn is_offline(&self) -> bool {
        self.sched_id != 0 && usize::from(self.sched_id) >= self.dir.online_schedulers()
    }

    #[inline(always)]
    fn sample_now_ns(&mut self) -> u64 {
        if self.timer_wheel.has_origin() {
            let tick = self.flight_turn_counter;
            self.flight_turn_counter = tick.wrapping_add(1);
            if (tick & 15) == 0 || self.cached_now_ns == 0 {
                let real = (self.timer_wheel.now().as_nanos() as u64).max(1);
                if real > self.cached_now_ns {
                    self.cached_now_ns = real;
                } else {
                    self.cached_now_ns = self.cached_now_ns.saturating_add(1);
                }
            } else {
                self.cached_now_ns = self.cached_now_ns.saturating_add(1);
            }
        } else {
            self.cached_now_ns = self
                .timer_wheel
                .current_ms
                .saturating_mul(1_000_000)
                .saturating_add(self.flight_seq)
                .max(1);
        }
        self.cached_now_ns
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn record_flight_event(
        &mut self,
        actor_gates: u32,
        pid: RawWord,
        home_tag: u8,
        reason: dreamvm_core_actor::DescheduleReason,
        kind: FlightKind,
        reductions: u32,
        peer_or_aux: u64,
    ) {
        let now_ns = self.cached_now_ns;
        self.local_flight_ring.record_local(
            &mut self.flight_seq,
            self.sched_id,
            pid,
            home_tag,
            reason,
            kind,
            reductions,
            peer_or_aux,
            now_ns,
        );
        if (actor_gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
            && !Arc::ptr_eq(&self.local_flight_ring, &self.flight_ring)
        {
            self.flight_ring.record_with_reason(
                self.sched_id,
                pid,
                home_tag,
                reason,
                kind,
                reductions,
                peer_or_aux,
            );
        }
    }

    #[inline(always)]
    fn transition_slot_wait(
        &self,
        slot_idx: u32,
        next: dreamvm_core_actor::WaitBucket,
        now_ns: u64,
    ) {
        if let Some(Some(ps)) = self.slot_arcs.get(slot_idx as usize) {
            ps.transition_wait_bucket(next, now_ns);
        } else if let Some(ps) = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx) {
            ps.transition_wait_bucket(next, now_ns);
        }
    }

    fn ensure_slot_len(&mut self, slot_idx: u32) {
        let need = (slot_idx as usize) + 1;
        self.slots.ensure_len(need);
        if self.slot_arcs.len() < need {
            let cap = (need + dreamvm_core_actor::ACTOR_SLOT_PAGE_MASK)
                & !dreamvm_core_actor::ACTOR_SLOT_PAGE_MASK;
            self.slot_arcs.resize_with(cap, || None);
            self.slot_active_pos.resize(cap, u32::MAX);
        }
    }

    #[inline]
    fn register_active_slot(&mut self, slot_idx: u32) {
        self.ensure_slot_len(slot_idx);
        let idx = slot_idx as usize;
        if self.slot_arcs[idx].is_none() {
            self.slot_arcs[idx] = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx);
        }
        if self.slot_active_pos[idx] == u32::MAX {
            let pos = self.active_slot_indices.len() as u32;
            self.active_slot_indices.push(slot_idx);
            self.slot_active_pos[idx] = pos;
        }
    }

    #[inline]
    fn unregister_active_slot(&mut self, slot_idx: u32) {
        let idx = slot_idx as usize;
        if let Some(arc_slot) = self.slot_arcs.get_mut(idx) {
            *arc_slot = None;
        }
        if let Some(&pos) = self.slot_active_pos.get(idx)
            && pos != u32::MAX
        {
            self.slot_active_pos[idx] = u32::MAX;
            self.active_slot_indices.swap_remove(pos as usize);
            if let Some(&moved_slot) = self.active_slot_indices.get(pos as usize) {
                self.slot_active_pos[moved_slot as usize] = pos;
            }
        }
    }

    /// Whether a process here runs or would return into generation `mod_id`. A queued or
    /// deferred spawn holds none: it picks its code when the process starts.
    fn holds_mod_id(&self, mod_id: u32) -> bool {
        self.slots
            .iter()
            .flatten()
            .any(|actor| actor.holds_mod_id(mod_id))
    }

    /// The index here of `pid`'s process, if it runs on this scheduler.
    pub fn local_index(&self, pid: RawWord) -> Option<u32> {
        let (sched, _, idx) = pid.as_pid()?;
        if sched == self.sched_id
            && let Some(Some(actor)) = self.slots.get(idx as usize)
            && actor.hot.pid == pid
        {
            return Some(idx);
        }
        let (owner, idx) = self.dir.slot_for_pid(pid)?.route();
        (owner == self.sched_id
            && self
                .slots
                .get(idx as usize)
                .and_then(Option::as_ref)
                .is_some_and(|actor| actor.hot.pid == pid))
        .then_some(idx)
    }

    #[inline]
    fn can_emigrate_actor(actor: &Actor) -> bool {
        actor.hot.home_tag == HomeTag::Beam
            && matches!(actor.exec.home, ExecutionHome::Beam(_))
            && actor.hot.gates & gate_bits::SUSPENDED_CONT == 0
            && !actor.hot.active_timer.is_some()
    }

    /// The scheduler the process at `slot_idx` is bound to, when that is not
    /// this one and it can move there now: a BEAM process between turns, with
    /// no timeout armed on this scheduler's timer wheel. A Rust process running
    /// BEAM code keeps its scheduler, which its native side is attached to. No process
    /// moves while a purge looks for users of old code ([`PurgeBarrier`]).
    fn bound_elsewhere(&self, slot_idx: u32) -> Option<u16> {
        if self.code_server.is_purging() {
            return None;
        }
        let actor = self.slots.get(slot_idx as usize)?.as_ref()?;
        let bound = actor.exec.cold_suspended.as_ref()?.bound_scheduler;
        let dest = bound.checked_sub(1)?;
        (dest != self.sched_id && Self::can_emigrate_actor(actor)).then_some(dest)
    }

    /// Evacuates unbound runnable BEAM processes off an offline scheduler onto `0..online_schedulers`,
    /// while parking processes pinned to this scheduler in `self.offline_bound` until this
    /// scheduler comes back online.
    fn evacuate_offline_run_queue(&mut self) {
        if !self.is_offline() || self.run_queue.is_empty() {
            return;
        }
        let online = self.dir.online_schedulers().max(1);
        let n = self.run_queue.len();
        for _ in 0..n {
            let Some(slot_idx) = self.run_queue.pop_front() else {
                break;
            };
            let decision = match self.slots.get(slot_idx as usize).and_then(Option::as_ref) {
                None => continue,
                Some(actor) if actor.hot.status != ActorStatus::Runnable => continue,
                Some(actor) => {
                    let bound = actor
                        .exec
                        .cold_suspended
                        .as_ref()
                        .map_or(0, |c| c.bound_scheduler);
                    if let Some(dest) = bound.checked_sub(1) {
                        if dest == self.sched_id || !Self::can_emigrate_actor(actor) {
                            Err(true)
                        } else if self.code_server.is_purging() {
                            Err(false)
                        } else {
                            Ok(dest)
                        }
                    } else if Self::can_emigrate_actor(actor) && !self.code_server.is_purging() {
                        let dest = ((usize::from(self.sched_id) + self.rr_evacuate as usize)
                            % online) as u16;
                        self.rr_evacuate = self.rr_evacuate.wrapping_add(1);
                        Ok(dest)
                    } else {
                        Err(false)
                    }
                }
            };
            match decision {
                Ok(dest) => self.emigrate(slot_idx, dest),
                Err(true) => {
                    if !self.offline_bound.contains(&slot_idx) {
                        self.offline_bound.push(slot_idx);
                    }
                }
                Err(false) => self.run_queue.push_back(slot_idx),
            }
        }
    }

    /// Hands the runnable process at `slot_idx` to scheduler `dest`, as OTP's
    /// `process_flag(scheduler, N)` moves the caller to the bound scheduler's run
    /// queue. Its pid keeps naming its first scheduler; signals follow the route
    /// `dest` sets when it adopts the process.
    fn emigrate(&mut self, slot_idx: u32, dest: u16) {
        let Some(actor) = self.slots.get_mut(slot_idx as usize).and_then(Option::take) else {
            return;
        };
        self.unregister_active_slot(slot_idx);
        if let Some(generation) = self.guests.remove(&slot_idx) {
            self.dir.shards[self.sched_id as usize].release_guest_slot(slot_idx, generation);
        }
        self.dir.shards[dest as usize].post_immigrant(actor);
        // Counted once posted, so a purge that starts later finds the process there.
        if let Some(publication) = &self.code_publication {
            publication
                .coord
                .barrier
                .emigrations
                .fetch_add(1, Ordering::Release);
        }
    }

    /// Takes in every process on its way here.
    fn adopt_immigrants(&mut self) {
        for actor in self.dir.shards[self.sched_id as usize].take_immigrants() {
            self.adopt_immigrant(actor);
            self.dir.shards[self.sched_id as usize].immigrant_settled();
        }
    }

    /// Takes in a process [`Self::emigrate`] moved here: at its pid's own index
    /// when the pid names this scheduler, otherwise at a guest index. The route
    /// is set before the slot's signals are drained, so a signal is either
    /// drained here now or its sender sees the new route and notifies this
    /// scheduler.
    fn adopt_immigrant(&mut self, actor: Actor) {
        let pid = actor.hot.pid;
        let Some(pid_slot) = self.dir.slot_for_pid(pid) else {
            return;
        };
        let idx = match pid.as_pid() {
            Some((sched, _, idx)) if sched == self.sched_id => idx,
            _ => {
                let (idx, generation) =
                    self.dir.shards[self.sched_id as usize].reserve_guest_slot();
                self.guests.insert(idx, generation);
                idx
            }
        };
        self.ensure_slot_len(idx);
        self.slot_arcs[idx as usize] = Some(Arc::clone(&pid_slot));
        self.slots[idx as usize] = Some(actor);
        self.register_active_slot(idx);
        pid_slot.clear_dirty_queued();
        pid_slot.set_route(self.sched_id, idx);
        self.drain_signals_for_slot(idx);
        if let Some(Some(actor)) = self.slots.get(idx as usize)
            && actor.hot.status == ActorStatus::Runnable
        {
            self.run_queue.push_back(idx);
        }
    }

    fn drain_pending_spawns(&mut self) {
        let shard_dir = &self.dir.shards[self.sched_id as usize];
        if !shard_dir.has_pending_spawns() {
            return;
        }
        self.drain_spawns.clear();
        shard_dir.drain_spawns(&mut self.drain_spawns);
        for item in shard_dir.take_control() {
            match item {
                ShardControl::TraceDelivered(barrier) => {
                    crate::system_trace::acknowledge_trace_delivered(&self.dir, &barrier);
                }
                ShardControl::Profile(spec) => self.profile = spec,
            }
            shard_dir.control_handled();
        }
        self.adopt_immigrants();
        if self.drain_spawns.is_empty() {
            self.dir.shards[self.sched_id as usize].finish_drain();
            return;
        }
        let mut batch = core::mem::replace(&mut self.drain_spawns, Vec::new_in(OriginAlloc::new()));
        batch.reverse();
        while let Some(req) = batch.pop() {
            self.instantiate_spawn(req);
        }
        if self.drain_spawns.capacity() < batch.capacity() {
            self.drain_spawns = batch;
        }
        self.dir.shards[self.sched_id as usize].finish_drain();
    }

    /// A BEAM child entering `module` at `entry_pc` with the elements of the
    /// argument list `args` in `X0..`. The list is copied onto the new heap first,
    /// as `erl_create_process` copies it, and stays there unreferenced.
    fn new_spawned_beam_actor(
        &self,
        req: &PendingSpawn,
        module: Arc<CodeModule>,
        active_mod_id: u32,
        entry_pc: u32,
        args: &DetachedTerm,
    ) -> Actor {
        let mut actor = Actor::new_beam(req.pid, module, req.young_cap, req.old_cap);
        actor
            .exec
            .heap
            .adopt_literals(&self.code_server.global_literals());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = active_mod_id;
        }
        actor.hot.pc = entry_pc;
        let list = args.materialize_into(&mut actor.exec.heap);
        let words = unpack_proper_list(&actor.exec.heap, list).unwrap_or_default();
        actor.reserve_x_regs(words.len());
        for (i, w) in words.into_iter().enumerate() {
            actor.set_reg(i, w);
        }
        actor.hot.young_top = actor.exec.heap.young_used() as u32;
        actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
        actor
    }

    /// A BEAM child that runs `erlang:apply(M, F, Args)`, as every OTP spawn does.
    fn new_spawned_apply_actor(
        &self,
        req: &PendingSpawn,
        mod_atom: u32,
        fun_atom: u32,
        args: &DetachedTerm,
    ) -> Actor {
        let mut heap = RegionOwner::with_literals(
            req.young_cap,
            req.old_cap,
            self.code_server.global_literals(),
        );
        let args = args.materialize_into(&mut heap);
        self.apply_actor(req.pid, heap, mod_atom, fun_atom, args)
    }

    /// A BEAM child that runs `erlang:apply(M, F, Args)`, with `args` on `heap`.
    fn apply_actor(
        &self,
        pid: RawWord,
        heap: RegionOwner,
        mod_atom: u32,
        fun_atom: u32,
        args: RawWord,
    ) -> Actor {
        let apply = Arc::new(CodeModule::new_ext_call_trampoline(
            dreamvm_core_word::ATOM_ERLANG,
            self.atoms.intern("apply"),
            3,
        ));
        let mut actor = Actor::new_beam_with_heap(pid, apply, heap);
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = u32::MAX;
        }
        actor.set_reg(0, RawWord::atom(mod_atom));
        actor.set_reg(1, RawWord::atom(fun_atom));
        actor.set_reg(2, args);
        actor
    }

    fn instantiate_spawn(&mut self, req: PendingSpawn) {
        if let SpawnTarget::BeamMfa {
            mod_atom,
            fun_atom,
            arity,
            ..
        } = &req.target
            && let Ok(arity) = u8::try_from(*arity)
            && !self.spawns_native_bif(*mod_atom, *fun_atom, arity)
            && (self.code_server.has_autoload_candidate(*mod_atom)
                || (self.code_server.get_active(*mod_atom).is_none()
                    && self.code_server.has_pending_on_load(*mod_atom)))
        {
            let m = *mod_atom;
            self.deferred_spawns.push((m, req));
            return;
        }
        let mut spawned_fun = match &req.target {
            SpawnTarget::BeamClosure { fun } => {
                Some(self.copy_spawned_fun(fun, req.young_cap, req.old_cap))
            }
            _ => None,
        };
        if let Some((module, _, 0)) = spawned_fun.as_ref().and_then(SpawnedFun::external)
            && (self.code_server.has_autoload_candidate(module)
                || (self.code_server.get_active(module).is_none()
                    && self.code_server.has_pending_on_load(module)))
        {
            self.deferred_spawns.push((module, req));
            return;
        }
        let slot_idx = req.slot_idx;
        self.ensure_slot_len(slot_idx);
        let spawned_mfa = match &req.target {
            SpawnTarget::BeamMfa {
                mod_atom,
                fun_atom,
                arity,
                ..
            } => u8::try_from(*arity)
                .ok()
                .map(|ar| (*mod_atom, *fun_atom, ar)),
            _ => None,
        };
        let built = match req.target {
            SpawnTarget::BeamMfa {
                mod_atom,
                fun_atom,
                ref args,
                arity,
            } => {
                let arity = u8::try_from(arity).ok();
                if let Some(arity) = arity
                    && self.spawns_native_bif(mod_atom, fun_atom, arity)
                {
                    let tramp = Arc::new(self.spawn_bif_trampoline(mod_atom, fun_atom, arity));
                    Ok(self.new_spawned_beam_actor(&req, tramp, u32::MAX, 0, args))
                } else if let Some(arity) = arity
                    && let Some((mod_id, entry_pc)) =
                        self.code_server.resolve_export(mod_atom, fun_atom, arity)
                    && let Some(mod_arc) = self.code_server.get_arc_by_id(mod_id)
                {
                    let module = Arc::clone(mod_arc);
                    Ok(self.new_spawned_beam_actor(&req, module, mod_id, entry_pc, args))
                } else if let Some(arity) = arity {
                    // Without current code the child calls `M:F/A` from a trampoline, so
                    // `error_handler` loads the module or the child exits `undef`, as OTP's
                    // child does from `erlang:apply/3`. Its current function is the spawned
                    // MFA meanwhile (`erl_create_process` sets `p->current` to it).
                    let tramp = Arc::new(CodeModule::new_ext_call_trampoline(
                        mod_atom, fun_atom, arity,
                    ));
                    Ok(self.new_spawned_beam_actor(&req, tramp, u32::MAX, 0, args))
                } else {
                    // More arguments than any function takes: `apply/3` exits the child with
                    // `system_limit` for a list too long for the registers, or `undef`.
                    Ok(self.new_spawned_apply_actor(&req, mod_atom, fun_atom, args))
                }
            }
            SpawnTarget::BeamClosure { .. } => match spawned_fun.take() {
                Some(fun) => self.build_closure_actor(req.pid, fun, req.young_cap, req.old_cap),
                None => unreachable!("a closure spawn copied its fun above"),
            },
            SpawnTarget::BeamOnLoad {
                mod_id, entry_pc, ..
            } => {
                if let Some(mod_arc) = self.code_server.get_arc_by_id(mod_id) {
                    let mut actor =
                        Actor::new_beam(req.pid, Arc::clone(mod_arc), req.young_cap, req.old_cap);
                    actor
                        .exec
                        .heap
                        .adopt_literals(&self.code_server.global_literals());
                    if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                        beam.active_mod_id = mod_id;
                    }
                    actor.hot.pc = entry_pc;
                    actor.hot.young_top = actor.exec.heap.young_used() as u32;
                    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
                    Ok(actor)
                } else {
                    Err(DetachedTerm::immediate(RawWord::atom(
                        dreamvm_core_word::ATOM_UNDEF,
                    )))
                }
            }
            SpawnTarget::RustHome(body) => Ok(Actor::new_rust_async(
                req.pid,
                body,
                req.young_cap,
                req.old_cap,
            )),
            SpawnTarget::RustFuture(mut fh) => {
                fh.set_pid(req.pid);
                Ok(Actor::new_with_home(
                    req.pid,
                    HomeTag::RustAsync,
                    ExecutionHome::RustFuture(fh),
                    req.young_cap,
                    req.old_cap,
                ))
            }
            SpawnTarget::RustService(svc) => Ok(Actor::new_with_home(
                req.pid,
                HomeTag::RustService,
                ExecutionHome::RustService(svc),
                req.young_cap,
                req.old_cap,
            )),
            SpawnTarget::RustFiber(fib) => Ok(Actor::new_with_home(
                req.pid,
                HomeTag::RustFiber,
                ExecutionHome::RustFiber(Box::new(dreamvm_core_actor::FiberHome::new(fib))),
                req.young_cap,
                req.old_cap,
            )),
            SpawnTarget::RustThread(th) => Ok(Actor::new_with_home(
                req.pid,
                HomeTag::RustThread,
                ExecutionHome::RustThread(th),
                req.young_cap,
                req.old_cap,
            )),
        };

        match built {
            Ok(mut actor) => {
                actor.hot.gates |= self.default_gates.load(Ordering::Relaxed);
                // A Rust service that traps exits does so from its start, as a
                // gen_server that sets the flag in `init`.
                actor.hot.trap_exit |= req.mem_opts.trap_exit;
                let spawn_now_ns = self.sample_now_ns();
                // Post-crash auto-arming (`ANY_RECENT_CRASH`): 1 relaxed `AtomicBool` load in
                // healthy steady state; only checks `RecentlyCrashedSet` after an abnormal exit.
                if !req.mem_opts.system && self.dir.any_recent_crash.load(Ordering::Relaxed) {
                    let mfa_cand = spawned_mfa.or_else(|| {
                        self.dir
                            .slot_for_pid(req.pid)
                            .and_then(|ps| ps.initial_call())
                    });
                    if let Some((m, f, a)) = mfa_cand
                        && !(m == dreamvm_core_word::ATOM_ERLANG && self.atoms.eq_str(f, "apply"))
                        && self.dir.should_auto_arm_shadow(
                            dreamvm_core_actor::RecentCrashKey::InitialMfa(m, f, a),
                            spawn_now_ns,
                        )
                    {
                        actor.hot.gates |= gate_bits::SHADOW_STACK | gate_bits::JIT_EXCLUDE;
                        let cold = ensure_cold_state(&mut actor.exec.cold_suspended);
                        cold.shadow_ring = Some(Box::new(dreamvm_core_actor::ShadowRing::new()));
                        cold.shadow_backtrace_depth = Some(32);
                    }
                }
                if self.dir.causal_contexts.has_ingress_rules()
                    && (actor.hot.gates & gate_bits::SEQ_CAUSAL) == 0
                    && let Some((m, f, a)) = spawned_mfa
                {
                    crate::provenance::maybe_arm_ingress_mfa(
                        &mut actor.hot.gates,
                        &mut actor.exec.cold_suspended,
                        &self.dir,
                        m,
                        f,
                        a,
                        actor.hot.pid,
                        spawn_now_ns,
                    );
                }
                self.record_flight_event(
                    actor.hot.gates,
                    actor.hot.pid,
                    actor.hot.home_tag as u8,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Spawn,
                    actor.hot.reds,
                    req.initial_link.map(|p| p.0).unwrap_or(0),
                );
                self.transition_slot_wait(
                    slot_idx,
                    dreamvm_core_actor::WaitBucket::RunQueueWait,
                    spawn_now_ns,
                );
                if req.mem_opts.bound_scheduler > 0 {
                    ensure_cold_state(&mut actor.exec.cold_suspended).bound_scheduler =
                        req.mem_opts.bound_scheduler;
                }
                if req.mem_opts.async_dist {
                    ensure_cold_state(&mut actor.exec.cold_suspended).async_dist = true;
                }
                if req.mem_opts.system {
                    ensure_cold_state(&mut actor.exec.cold_suspended).system_process = true;
                }
                if req.mem_opts.priority != dreamvm_core_actor::ProcessPriority::Normal {
                    ensure_cold_state(&mut actor.exec.cold_suspended).priority =
                        req.mem_opts.priority;
                }
                let max_heap = req
                    .mem_opts
                    .max_heap
                    .unwrap_or_else(|| self.code_server.system_max_heap_size());
                // Both binary virtual heaps start at the process floor
                // (`erl_create_process`).
                let system_vheap =
                    crate::beam_ops::system_min_bin_vheap_size(Some(&self.code_server));
                let min_vheap = if req.mem_opts.min_bin_vheap_size > 0 {
                    crate::beam_ops::process_min_bin_vheap_size(
                        req.mem_opts.min_bin_vheap_size as usize,
                        system_vheap,
                    )
                } else {
                    system_vheap
                };
                actor.exec.heap.bin_vheap_limit = min_vheap * 8;
                actor.exec.heap.bin_old_vheap_limit = min_vheap * 8;
                if max_heap != MaxHeapSize::DEFAULT
                    || req.mem_opts.off_heap_message_queue
                    || min_vheap != 46_422
                    || req.mem_opts.min_heap_size > 0
                {
                    let cold = ensure_cold_state(&mut actor.exec.cold_suspended);
                    cold.max_heap = max_heap;
                    cold.off_heap_message_queue = req.mem_opts.off_heap_message_queue;
                    if req.mem_opts.min_heap_size > 0 {
                        cold.min_heap_size = req.mem_opts.min_heap_size;
                    }
                    cold.min_bin_vheap_size = min_vheap as u64;
                }
                if let Some(n) = req.mem_opts.fullsweep_after {
                    ensure_cold_state(&mut actor.exec.cold_suspended).fullsweep_after = Some(n);
                }
                if let Some(leader) = &req.group_leader {
                    actor.set_group_leader(leader);
                }
                for (key, value) in &req.dictionary {
                    dreamvm_core_actor::exchange_pdict_entry(
                        &mut actor.exec.cold_suspended,
                        &mut actor.exec.heap,
                        *key,
                        Some(value.clone()),
                    );
                }
                if let Some((clock, lastcnt, token)) = &req.seq_token {
                    dreamvm_core_actor::kernel::install_seq_token(
                        &mut actor, &self.dir, *clock, *lastcnt, token,
                    );
                }
                if !req.trace.is_empty() {
                    let cold = ensure_cold_state(&mut actor.exec.cold_suspended);
                    dreamvm_core_actor::apply_inherited_trace(
                        &mut actor.hot.gates,
                        cold,
                        &req.trace,
                    );
                }
                if let Some(lp) = req.initial_link
                    && !actor.exec.links.contains(&lp)
                {
                    actor.exec.links.push(lp);
                }
                if let Some(link) = req.initial_remote_link {
                    ensure_cold_state(&mut actor.exec.cold_suspended)
                        .remote_links
                        .push(link);
                }
                if let Some(mon) = req.initial_monitor {
                    actor.exec.monitors.push(mon);
                }
                self.register_active_slot(slot_idx);
                if let Some(parent_w) = req.initial_link
                    && parent_w.as_pid().is_some()
                    && let Some(Some(ps)) = self.slot_arcs.get(slot_idx as usize)
                    && ps.parent_pid().is_none()
                {
                    ps.set_parent_pid(parent_w);
                }
                self.sync_pid_slot_telemetry(&actor, slot_idx);
                self.slots[slot_idx as usize] = Some(actor);
                if let Some(reply) = &req.spawn_reply {
                    self.send_spawn_reply(req.pid, reply);
                }
                self.run_queue.push_back(slot_idx);
                if self.profile.is_some() {
                    self.emit_profile_proc(slot_idx, true);
                }
                self.drain_signals_for_slot(slot_idx);
            }
            Err(undef_reason) => {
                if let Some(reply) = &req.spawn_reply {
                    self.send_spawn_reply(req.pid, reply);
                }
                self.terminated_count = self.terminated_count.wrapping_add(1);
                self.dir.shards[self.sched_id as usize].note_exit_started();
                // The pid could be registered and own ports and tables from its
                // reservation on, so the exit releases them as any other does.
                self.dir.unregister_pid(req.pid);
                let subs = self.dir.subsystems();
                let port_notices = subs
                    .as_ref()
                    .map(|subs| subs.on_exit_close_ports(req.pid, &undef_reason))
                    .unwrap_or_default();
                let queued = self.dir.begin_exit(req.pid);
                if let Some(subs) = &subs {
                    subs.on_exit_release_tables(req.pid);
                    subs.on_exit_owner_resources(req.pid, &undef_reason);
                }
                if let Some(lp) = req.initial_link {
                    self.route_signal(
                        lp,
                        SignalEnvelope::Exit {
                            from: req.pid,
                            reason: undef_reason.clone(),
                            linked: true,
                            direct_kill: false,
                            seq_token: None,
                        },
                    );
                }
                if let Some(mon) = req.initial_monitor {
                    self.route_signal(
                        mon.observer_pid,
                        SignalEnvelope::Down {
                            monitor_ref: mon.monitor_ref,
                            dead_pid: req.pid,
                            named_target_atom: mon.named_target_atom,
                            reason: undef_reason.clone(),
                        },
                    );
                }
                if let Some(queued) = queued {
                    self.dir.answer_signals_after_exit(req.pid, queued);
                }
                if !port_notices.is_empty()
                    && let Some(subs) = &subs
                {
                    subs.deliver_port_notices(port_notices);
                }
                let record = CompletedActorRecord {
                    normal_return: None,
                    uncaught_exception: Some((ATOM_ERROR, undef_reason.clone())),
                    exit_reason: undef_reason,
                    total_reds: 0,
                };
                self.finalize_exit(slot_idx, req.pid, record, None);
            }
        }
    }

    /// Sends the `{Tag, Ref, ok, Child}` a spawn owes its requester, ahead of every signal
    /// the child sends.
    fn send_spawn_reply(&mut self, child: RawWord, reply: &dreamvm_core_actor::PendingSpawnReply) {
        if !reply.reply_mode.reports_success() {
            return;
        }
        let mut heap = RegionOwner::with_capacity(16, 0);
        let tag = reply.reply_tag.materialize_into(&mut heap);
        let ref_w = dreamvm_core_actor::alloc_local_ref_on_owner(&mut heap, reply.req_ref_id);
        heap.reserve_young(5);
        let top = heap.young_top;
        let fields = [tag, ref_w, RawWord::atom(ATOM_OK), child];
        heap.young[top] = RawWord::tuple_header(fields.len());
        heap.young[top + 1..top + 5].copy_from_slice(&fields);
        heap.young_top = top + 5;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
        let payload = DetachedTerm::from_owner(&mut heap, tuple);
        let signal = match reply.reply_seq_token.clone() {
            Some(seq_token) => SignalEnvelope::TracedMessage {
                from: child,
                payload,
                seq_token,
            },
            None => SignalEnvelope::Message {
                from: child,
                payload,
            },
        };
        self.route_signal(reply.requester_pid, signal);
    }

    /// Copies the fun of a `spawn(Fun)` onto its child's heap.
    fn copy_spawned_fun(&self, fun: &DetachedTerm, young_cap: usize, old_cap: usize) -> SpawnedFun {
        let mut heap =
            RegionOwner::with_literals(young_cap, old_cap, self.code_server.global_literals());
        let word = fun.materialize_into(&mut heap);
        let closure = heap
            .with_turn_read(word, |read, _| {
                let s = read.space_slice(word.0);
                let idx = word.ptr_index();
                let hdr = s.get(idx)?.0;
                if (hdr & HDR_SUBTAG_MASK) != HDR_CLOSURE {
                    return None;
                }
                let payload = RawWord::header_payload(hdr);
                Some(SpawnedClosure {
                    flags: ((hdr >> 7) & 0xFF) as u8,
                    packed: s.get(idx + 1)?.0,
                    env: s.get(idx + 2..idx + 2 + payload)?.to_vec(),
                })
            })
            .flatten();
        SpawnedFun {
            heap,
            word,
            closure,
        }
    }

    /// Whether a local or native fun takes arguments, so `spawn(Fun)`'s call with
    /// none fails with `badarity`.
    fn closure_takes_arguments(&self, closure: &SpawnedClosure) -> bool {
        let SpawnedClosure { flags, packed, .. } = *closure;
        if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            return false;
        }
        if (flags & dreamvm_core_word::CLOSURE_FLAG_NATIVE_FUN) != 0 {
            return (packed & 0xFF) != 0;
        }
        let mod_id = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
            Some(packed as u32)
        } else {
            self.code_server.active_id_of(packed as u32)
        };
        mod_id
            .and_then(|mod_id| self.code_server.fun_code(mod_id))
            .and_then(|code| Some(code.lambdas().get((packed >> 32) as usize)?.arity != 0))
            .unwrap_or(false)
    }

    /// Whether a child spawned on `M:F/A` starts in a one-call trampoline into the native
    /// BIF. `erlang:hibernate/0` is an instruction only where code calls it directly;
    /// spawned, OTP runs its loaded Erlang fallback, so the child waits inside
    /// `erlang:hibernate/0` instead of returning from it at once.
    fn spawns_native_bif(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> bool {
        crate::beam_ops::is_native_bif_mfa_with_cs(
            Some(&self.atoms),
            Some(&self.code_server),
            mod_atom,
            fun_atom,
            arity,
        ) && !(mod_atom == dreamvm_core_word::ATOM_ERLANG
            && arity == 0
            && self.atoms.eq_str(fun_atom, "hibernate")
            && self
                .code_server
                .resolve_export(mod_atom, fun_atom, 0)
                .is_some())
    }

    fn spawn_bif_trampoline(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> CodeModule {
        let mut module = CodeModule::new_ext_call_trampoline(mod_atom, fun_atom, arity);
        if mod_atom == dreamvm_core_word::ATOM_ERLANG
            && arity == 2
            && self.atoms.eq_str(fun_atom, "apply")
        {
            // A failed fun call in a spawned apply/2 reports apply/2 as its frame.
            module.functions = Box::new_in(
                [dreamvm_core_code::FunctionDesc {
                    fun_atom,
                    arity,
                    is_exported: false,
                    func_info_pc: 0,
                    entry_pc: 0,
                }],
                OriginAlloc::new(),
            );
        }
        module
    }

    /// The child of `spawn(Fun)`, which runs `erlang:apply(Fun, [])`. Its heap
    /// holds what `erl_create_process` copies: the fun and the cell of the list
    /// `[Fun, []]` whose tail `erlang.erl` builds as a literal.
    fn build_closure_actor(
        &self,
        pid: RawWord,
        fun: SpawnedFun,
        young_cap: usize,
        old_cap: usize,
    ) -> Result<Actor, DetachedTerm> {
        let external = fun.external();
        let SpawnedFun {
            heap: mut temp_heap,
            word: fun_w,
            closure,
        } = fun;
        let Some(closure) = closure else {
            return Err(DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)));
        };
        if self.closure_takes_arguments(&closure) {
            // OTP's child runs `erlang:apply(Fun, Args)`; a fun of another arity
            // ends it with `{badarity, {Fun, Args}}` from that call.
            let args = alloc_list(&mut temp_heap, &[fun_w, RawWord::nil()]);
            let apply = self.atoms.intern("apply");
            return Ok(self.apply_actor(
                pid,
                temp_heap,
                dreamvm_core_word::ATOM_ERLANG,
                apply,
                args,
            ));
        }
        let _ = alloc_list(&mut temp_heap, &[fun_w]);
        let SpawnedClosure {
            flags,
            packed,
            env: env_words,
        } = closure;

        if let Some((mod_atom, fun_atom, 0)) = external {
            let arity = 0;
            if self.spawns_native_bif(mod_atom, fun_atom, arity) {
                let tramp = Arc::new(CodeModule::new_ext_call_trampoline(
                    mod_atom, fun_atom, arity,
                ));
                let mut actor = Actor::new_beam_with_heap(pid, tramp, temp_heap);
                if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                    beam.active_mod_id = u32::MAX;
                }
                actor.hot.pc = 0;
                return Ok(actor);
            }
            // Without current code the child runs `erlang:apply(M, F, Args)`, as every OTP
            // spawn does, so `error_handler` loads the module or the child exits `undef`.
            let resolved = self
                .code_server
                .resolve_export(mod_atom, fun_atom, arity)
                .and_then(|(mod_id, entry_pc)| {
                    Some((mod_id, entry_pc, self.code_server.get_arc_by_id(mod_id)?))
                });
            let Some((mod_id, entry_pc, mod_arc)) = resolved else {
                let heap = RegionOwner::with_literals(
                    young_cap,
                    old_cap,
                    self.code_server.global_literals(),
                );
                return Ok(self.apply_actor(pid, heap, mod_atom, fun_atom, RawWord::nil()));
            };
            let mut actor = Actor::new_beam_with_heap(pid, Arc::clone(mod_arc), temp_heap);
            if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                beam.active_mod_id = mod_id;
            }
            actor.hot.pc = entry_pc;
            return Ok(actor);
        }

        // Apply preserves an external fun's descriptor when raising badarity.
        // It also handles wire, native, and purged funs through normal dispatch.
        let has_mod_id = (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0;
        let generation = has_mod_id
            .then(|| self.code_server.fun_generation(packed as u32))
            .flatten()
            .map(|(id, _)| id);
        if (flags & (CLOSURE_FLAG_WIRE_FUN | CLOSURE_FLAG_EXT_FUN)) != 0
            || (flags & dreamvm_core_word::CLOSURE_FLAG_NATIVE_FUN) != 0
            || (has_mod_id && generation.is_none())
        {
            let apply_atom = self.atoms.intern("apply");
            let apply = self.spawn_bif_trampoline(dreamvm_core_word::ATOM_ERLANG, apply_atom, 2);
            let mut actor = Actor::new_beam_with_heap(pid, Arc::new(apply), temp_heap);
            if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                beam.active_mod_id = u32::MAX;
            }
            actor.hot.pc = 0;
            actor.set_reg(0, fun_w);
            actor.set_reg(1, RawWord::nil());
            return Ok(actor);
        }

        let lam_idx = (packed >> 32) as usize;
        let mod_id = if let Some(id) = generation {
            id
        } else {
            let def_mod_atom = packed as u32;
            let Some(id) = self.code_server.active_id_of(def_mod_atom) else {
                return Err(DetachedTerm::immediate(RawWord::atom(
                    dreamvm_core_word::ATOM_UNDEF,
                )));
            };
            id
        };
        let Some(mod_arc) = self.code_server.get_arc_by_id(mod_id) else {
            return Err(DetachedTerm::immediate(RawWord::atom(ATOM_BADFUN)));
        };
        let Some(&lam) = mod_arc.lambdas.get(lam_idx) else {
            return Err(DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)));
        };
        let mut actor = Actor::new_beam_with_heap(pid, Arc::clone(mod_arc), temp_heap);
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = mod_id;
        }
        actor.hot.pc = lam.entry_pc;
        actor.reserve_x_regs(env_words.len());
        for (i, &w) in env_words.iter().enumerate() {
            actor.set_reg(i, w);
        }
        Ok(actor)
    }

    fn sync_pid_slot_telemetry(&self, actor: &Actor, slot_idx: u32) {
        let fallback_arc;
        let ps: &dreamvm_core_actor::kernel::PidSlot =
            if let Some(Some(arc)) = self.slot_arcs.get(slot_idx as usize) {
                arc.as_ref()
            } else if let Some(arc) = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx) {
                fallback_arc = arc;
                fallback_arc.as_ref()
            } else {
                return;
            };
        let cold = actor.exec.cold_suspended.as_deref();
        let is_hib = cold.is_some_and(|c| c.hibernated == Some(Hibernation::DiscardStack))
            && actor.hot.status == ActorStatus::WaitingRecv;
        let parked_bif = cold.and_then(|c| c.parked_bif.as_ref());
        // Skip `CodeServer` lookup + `current_mfa` binary search whenever the actor
        // parks at the same `(active_mod_id, pc)` as its previous turn.
        let mod_pc_key = if is_hib {
            u64::MAX - 1
        } else if parked_bif.is_some() {
            u64::MAX
        } else if let ExecutionHome::Beam(beam) = &actor.exec.home {
            (u64::from(beam.active_mod_id) << 32) | u64::from(actor.hot.pc)
        } else {
            u64::MAX - 2
        };
        let current = (mod_pc_key == u64::MAX || !ps.is_at_mod_pc(mod_pc_key)).then(|| {
            let cur_mfa = if is_hib {
                let erl_a = self.atoms.intern("erlang");
                let hib_a = self.atoms.intern("hibernate");
                Some((erl_a, hib_a, 3i16))
            } else if let Some(parked) = parked_bif {
                let (m_atom, f_atom, arity) = parked.trap_mfa;
                Some((m_atom, f_atom, i16::from(arity)))
            } else if let ExecutionHome::Beam(beam) = &actor.exec.home {
                running_code(beam, &self.code_server)
                    .and_then(|code| code.current_mfa(actor.hot.pc))
                    .map(|(m_atom, f_atom, arity)| (m_atom, f_atom, i16::from(arity)))
            } else if let Some(dreamvm_core_actor::ParkedActivation::Beam(b)) =
                cold.and_then(|c| c.caller_frames.last())
            {
                let (m_atom, f_atom, arity) = b.call_site.callee_mfa;
                Some((m_atom, f_atom, i16::from(arity)))
            } else {
                let mod_a = self.atoms.intern("dreamvm_native");
                let fn_a = self.dir.native_type_name(actor.hot.pid).unwrap_or_else(|| {
                    let kind = match &actor.exec.home {
                        ExecutionHome::RustFiber(_) => "fiber",
                        ExecutionHome::RustThread(_) => "thread",
                        ExecutionHome::RustService(_) => "gen_server",
                        _ => "async",
                    };
                    self.atoms.intern(kind)
                });
                Some((mod_a, fn_a, -1i16))
            };
            (mod_pc_key, cur_mfa)
        });
        let has_parked_beam = cold.is_some_and(|c| {
            c.caller_frames
                .iter()
                .any(|f| matches!(f, dreamvm_core_actor::ParkedActivation::Beam(_)))
        });
        let mut frames = dreamvm_core_actor::kernel::ParkedFrames::NONE;
        if matches!(actor.exec.home, ExecutionHome::Beam(_)) || has_parked_beam {
            let mut bloom = 0u64;
            let mut top_caller = u64::MAX;
            let mut exact_mods = [u32::MAX; 8];
            let mut exact_len = 0usize;
            let mut overflow = false;
            let mut push_mod = |mid: u32| {
                bloom |= dreamvm_core_actor::mod_id_bloom_mask(mid);
                if exact_mods[..exact_len].contains(&mid) {
                    return;
                }
                if exact_len < 8 {
                    exact_mods[exact_len] = mid;
                    exact_len += 1;
                } else {
                    overflow = true;
                }
            };
            if let ExecutionHome::Beam(beam) = &actor.exec.home {
                for frame in beam.call_frames.iter().rev() {
                    push_mod(frame.caller_mod_id);
                    if top_caller == u64::MAX && frame.caller_mod_id != beam.active_mod_id {
                        top_caller =
                            (u64::from(frame.caller_mod_id) << 32) | u64::from(frame.ret_pc);
                    }
                }
                for catch in beam.catch_frames.iter() {
                    push_mod(catch.mod_id);
                }
            }
            if let Some(c) = cold {
                for act in c.caller_frames.iter().rev() {
                    if let dreamvm_core_actor::ParkedActivation::Beam(b) = act {
                        if matches!(
                            b.call_site.completion,
                            dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                        ) {
                            push_mod(b.beam.active_mod_id);
                            push_mod(b.call_site.caller_mod_id);
                        }
                        for frame in b.beam.call_frames.iter().rev() {
                            push_mod(frame.caller_mod_id);
                        }
                        for catch in b.beam.catch_frames.iter() {
                            push_mod(catch.mod_id);
                        }
                    }
                }
            }
            frames = dreamvm_core_actor::kernel::ParkedFrames {
                bloom,
                caller_mod_pc: top_caller,
                mods: exact_mods,
                overflow,
            };
        }
        ps.publish_code_position(current, frames);
        let heap_words = actor.exec.heap.total_heap_words() as u64;
        if ps.total_heap_words.load(Ordering::Relaxed) != heap_words {
            ps.total_heap_words.store(heap_words, Ordering::Release);
        }
        let minor_gcs = actor.exec.heap.minor_gc_count as u64;
        if ps.minor_gc_count.load(Ordering::Relaxed) != minor_gcs {
            ps.minor_gc_count.store(minor_gcs, Ordering::Release);
        }
        let qlen = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u32;
        if ps.msg_queue_len.load(Ordering::Relaxed) != qlen {
            ps.msg_queue_len.store(qlen, Ordering::Release);
        }
        let waiting = matches!(
            actor.hot.status,
            ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::WaitingNative
        );
        let parked_on_port = cold.is_some_and(|c| c.parked_on_busy_port);
        let suspended_bit = if actor.hot.status == ActorStatus::Suspended || parked_on_port {
            dreamvm_core_actor::PROC_FLAG_SUSPENDED
        } else {
            0
        };
        let flags =
            dreamvm_core_actor::pack_proc_flags(actor.hot.trap_exit, waiting, actor.native_state())
                | suspended_bit
                | (u32::from(actor.priority_messages())
                    * dreamvm_core_actor::PROC_FLAG_PRIORITY_MESSAGES)
                | (u32::from(cold.is_some_and(|c| c.system_process))
                    * dreamvm_core_actor::PROC_FLAG_SYSTEM)
                | (u32::from(cold.is_some_and(|c| c.async_dist)) * PROC_FLAG_ASYNC_DIST);
        if ps.proc_flags_bits.load(Ordering::Relaxed) != flags {
            ps.proc_flags_bits.store(flags, Ordering::Release);
        }
        let max_heap = cold.map_or(MaxHeapSize::DEFAULT, |c| c.max_heap).pack();
        if ps.max_heap_packed.load(Ordering::Relaxed) != max_heap {
            ps.max_heap_packed.store(max_heap, Ordering::Release);
        }
        let off_heap = cold.is_some_and(|c| c.off_heap_message_queue);
        if ps.is_off_heap_message_queue() != off_heap {
            ps.set_off_heap_message_queue(off_heap);
        }
        publish_monitors(ps, actor);
    }

    /// Sends `{profile, Pid, active | inactive, Where, Ts}` for a runnable-state edge
    /// of the process in `slot_idx` (`profile_runnable_proc`, `erl_trace.c`). The
    /// profiler itself is never profiled. Callers check `self.profile` first.
    fn emit_profile_proc(&mut self, slot_idx: u32, active: bool) {
        let Some(spec) = self.profile.as_ref().filter(|p| p.runnable_procs) else {
            return;
        };
        let (receiver, ts_kind) = (spec.receiver, spec.timestamp);
        // A port profiler receives events as port output, which the port host does
        // not take from the scheduler; process profilers are served.
        if receiver.as_pid().is_none() {
            return;
        }
        let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) else {
            return;
        };
        let pid = actor.hot.pid;
        if pid == receiver {
            return;
        }
        let mfa = current_mfa(actor, &self.code_server);
        let payload = crate::trace_ops::profile_message(&self.atoms, ts_kind, pid, active, mfa);
        let _ = self
            .dir
            .send_signal(receiver, SignalEnvelope::Message { from: pid, payload });
    }

    fn drain_all_signals(&mut self) {
        self.drain_dirty.clear();
        self.dir.shards[self.sched_id as usize].drain_dirty_slots(&mut self.drain_dirty);
        if self.drain_dirty.is_empty() {
            return;
        }
        let mut dirty_batch =
            core::mem::replace(&mut self.drain_dirty, Vec::new_in(OriginAlloc::new()));
        for &slot_idx in &dirty_batch {
            self.drain_signals_for_slot(slot_idx);
        }
        dirty_batch.clear();
        if self.drain_dirty.capacity() < dirty_batch.capacity() {
            self.drain_dirty = dirty_batch;
        }
    }

    fn drain_signals_for_slot(&mut self, slot_idx: u32) {
        let idx = slot_idx as usize;
        if self.slots.get(idx).and_then(Option::as_ref).is_none() {
            if let Some(ps) = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx) {
                ps.clear_dirty_queued();
            }
            return;
        }
        if self.slot_arcs.get(idx).and_then(Option::as_ref).is_none() {
            self.ensure_slot_len(slot_idx);
            self.slot_arcs[idx] = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx);
        }
        let (has_sigs, killed_flag) = {
            let Some(Some(ps)) = self.slot_arcs.get(idx) else {
                return;
            };
            ps.clear_dirty_queued();
            let s = ps.has_pending_signals();
            let k = ps.is_killed();
            if !s && !k {
                return;
            }
            if s {
                self.drain_signals.clear();
                ps.drain_into(&mut self.drain_signals);
            }
            (s, k)
        };
        let mut term_reason: Option<DetachedTerm> = None;
        let mut unfolded: Vec<SignalEnvelope, OriginAlloc<Processes>> =
            Vec::new_in(OriginAlloc::new());
        let was_runnable = self
            .slots
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|actor| actor.hot.status == ActorStatus::Runnable);
        let mut any_woke = false;
        // Trace events of collections other processes requested, each collection's reply
        // after its own events (OTP's system task replies once the collection ran), and
        // whether one of them reached `max_heap_size` with `kill`.
        let mut gc_request_events: Vec<GcRequestWork> = Vec::new();
        let mut max_heap_killed = false;
        if has_sigs {
            let mut batch =
                core::mem::replace(&mut self.drain_signals, Vec::new_in(OriginAlloc::new()));
            batch.reverse();
            if let Some(Some(actor)) = self.slots.get_mut(idx) {
                let monitored = self.dir.monitor_flags.get()
                    & dreamvm_core_actor::trace_registry::MONITOR_TURN_MASK;
                if monitored != 0 {
                    begin_monitored(&self.dir, monitored, &mut actor.exec.mailbox);
                }
                let mut receive_traced = (actor.hot.gates & gate_bits::TRACE_SEND_RECV) != 0;
                while let Some(sig) = batch.pop() {
                    let changes_tracing = matches!(sig, SignalEnvelope::SetTrace { .. });
                    if matches!(sig, SignalEnvelope::DisplayBacktrace { .. }) {
                        display_backtrace_of(actor, &self.code_server, &self.atoms);
                    }
                    let sig = match sig {
                        SignalEnvelope::ProcessInfoRequest {
                            requester,
                            items,
                            arity,
                        } if matches!(actor.exec.home, ExecutionHome::Beam(_))
                            || matches!(
                                arity,
                                1 | 2
                                    | SET_SAVE_CALLS_ASK
                                    | DEBUGGER_INSPECT_ASK
                                    | TRACE_INFO_ASK
                                    | SHADOW_STACK_INSPECT_ASK
                                    | LINEAGE_INSPECT_ASK
                                    | CAUSAL_CONTEXT_INSPECT_ASK
                            ) =>
                        {
                            let ask = ProcessInfoAsk {
                                requester,
                                items,
                                arity,
                            };
                            let scope = SignalScope {
                                xregs: &mut self.xregs,
                                fregs: &mut self.fregs,
                                code_server: &self.code_server,
                                atoms: &self.atoms,
                                dir: &self.dir,
                                timer_wheel: &mut self.timer_wheel,
                                outbox: &mut self.outbox,
                                young_cap: self.default_young_cap,
                                old_cap: self.default_old_cap,
                            };
                            if matches!(actor.exec.home, ExecutionHome::Beam(_)) {
                                answer_process_info(actor, ask, scope, false);
                            } else {
                                answer_rust_home_process_info(actor, ask, scope);
                            }
                            continue;
                        }
                        SignalEnvelope::GarbageCollect {
                            requester,
                            major,
                            reply_true,
                            reply_false,
                        } if matches!(actor.exec.home, ExecutionHome::Beam(_)) => {
                            let scope = SignalScope {
                                xregs: &mut self.xregs,
                                fregs: &mut self.fregs,
                                code_server: &self.code_server,
                                atoms: &self.atoms,
                                dir: &self.dir,
                                timer_wheel: &mut self.timer_wheel,
                                outbox: &mut self.outbox,
                                young_cap: self.default_young_cap,
                                old_cap: self.default_old_cap,
                            };
                            let (_, killed, events) =
                                collect_on_request(actor, major, scope).unwrap_or_default();
                            // OTP answers once the collection request ran, even when
                            // `max_heap_size` killed the process in it.
                            let _ = reply_false;
                            gc_request_events.push(GcRequestWork {
                                events,
                                reply: Some((requester, actor.hot.pid, reply_true)),
                            });
                            if killed {
                                max_heap_killed = true;
                                term_reason = Some(DetachedTerm::immediate(RawWord::atom(
                                    self.dir.atom_killed,
                                )));
                                break;
                            }
                            continue;
                        }
                        SignalEnvelope::GarbageCollect {
                            requester,
                            major,
                            reply_true,
                            ..
                        } => {
                            let reclaimed = dreamvm_core_actor::kernel::collect_for_request(
                                actor, major, requester, reply_true, &self.dir,
                            );
                            self.code_server.record_garbage_collection(reclaimed as u64);
                            continue;
                        }
                        SignalEnvelope::CopyLiterals {
                            requester,
                            phase,
                            request,
                        } if matches!(actor.exec.home, ExecutionHome::Beam(_)) => {
                            let scope = SignalScope {
                                xregs: &mut self.xregs,
                                fregs: &mut self.fregs,
                                code_server: &self.code_server,
                                atoms: &self.atoms,
                                dir: &self.dir,
                                timer_wheel: &mut self.timer_wheel,
                                outbox: &mut self.outbox,
                                young_cap: self.default_young_cap,
                                old_cap: self.default_old_cap,
                            };
                            let (survived, events) =
                                answer_copy_literals(actor, requester, phase, *request, scope);
                            gc_request_events.push(GcRequestWork {
                                events,
                                reply: None,
                            });
                            if !survived {
                                max_heap_killed = true;
                                term_reason = Some(DetachedTerm::immediate(RawWord::atom(
                                    self.dir.atom_killed,
                                )));
                                break;
                            }
                            continue;
                        }
                        other => other,
                    };
                    if receive_traced {
                        queue_receive_trace(actor, &sig);
                    }
                    if (actor.hot.gates & gate_bits::TRACE_PROCS) != 0 {
                        trace_link_signal(actor, &sig, &self.dir, &self.code_server, &self.atoms);
                    }
                    let was_dirty_waiter = actor
                        .exec
                        .cold_suspended
                        .as_ref()
                        .is_some_and(|c| c.parked_on_dirty_nif);
                    let folded =
                        fold_signal_into_actor(actor, sig, &self.dir, &mut self.timer_wheel);
                    if was_dirty_waiter
                        && !actor
                            .exec
                            .cold_suspended
                            .as_ref()
                            .is_some_and(|c| c.parked_on_dirty_nif)
                    {
                        self.dir.shards[self.sched_id as usize].dec_dirty_waiters();
                    }
                    if changes_tracing {
                        // Messages queued behind a trace change in the same batch see it.
                        receive_traced = (actor.hot.gates & gate_bits::TRACE_SEND_RECV) != 0;
                    }
                    match folded {
                        SignalFoldResult::KeepRunning { woke } => {
                            any_woke |= woke;
                        }
                        SignalFoldResult::Terminate { reason } => {
                            term_reason = Some(reason);
                            break;
                        }
                    }
                }
                if monitored != 0 {
                    let report = end_monitored(monitored, &mut actor.exec.mailbox);
                    send_monitor_report(&self.dir, &self.atoms, actor.hot.pid, report);
                }
                // A process that does not run after its signals spent their
                // reductions in a scheduling of its own, which `erts_schedule` still
                // adds to its reductions before scheduling it out.
                if actor.hot.status != ActorStatus::Runnable {
                    if actor.hot.status == ActorStatus::WaitingNative {
                        flush_receive_traces(actor, &self.dir, &self.code_server, &self.atoms);
                    }
                    let slice = CONTEXT_REDS as u32;
                    let (left, past) = bill_between_turns(actor, slice);
                    let spent = u64::from(slice - left).saturating_add(past);
                    actor.hot.total_reds = actor.hot.total_reds.saturating_add(spent);
                }
            }
            // Signals behind the one that ended the process are answered as
            // signals to an exited process (`erts_proc_sig_handle_exit`).
            if term_reason.is_some() {
                while let Some(sig) = batch.pop() {
                    unfolded.push(sig);
                }
            }
            batch.clear();
            if self.drain_signals.capacity() < batch.capacity() {
                self.drain_signals = batch;
            }
            let qlen = self
                .slots
                .get(slot_idx as usize)
                .and_then(Option::as_ref)
                .map_or(0, |a| a.exec.mailbox.unread_len(a.hot.msg_head) as u32);
            if let Some(Some(ps)) = self.slot_arcs.get(idx) {
                ps.finish_folding_signals(qlen);
            }
        }
        if let Some(pid) = self
            .slots
            .get(idx)
            .and_then(Option::as_ref)
            .map(|a| a.hot.pid)
        {
            for work in gc_request_events {
                for ev in work.events {
                    self.dispatch_turn_event(slot_idx, pid, ev);
                }
                if let Some((requester, from, payload)) = work.reply {
                    let _ = self
                        .dir
                        .send_signal(requester, SignalEnvelope::Message { from, payload });
                }
            }
        }
        if max_heap_killed {
            self.report_max_heap_size_reached(slot_idx);
        }
        let post_killed = self
            .slot_arcs
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|ps| ps.is_killed());
        if term_reason.is_none() && (killed_flag || post_killed) {
            term_reason = Some(DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed)));
        }
        if let Some(reason) = term_reason {
            self.terminate_actor_answering(slot_idx, false, None, None, reason, unfolded);
        } else {
            if let Some(Some(actor)) = self.slots.get(idx) {
                self.sync_pid_slot_telemetry(actor, slot_idx);
            }
            // A signal later in the batch can suspend the process the earlier one woke.
            // Suspending keeps the status it had (`Runnable`), so its resume wakes it.
            // Conversely, a process that started this drain already `Runnable` is already
            // on `run_queue`, so a suspend+resume inside the batch must not queue it twice.
            let still_runnable = self
                .slots
                .get(idx)
                .and_then(Option::as_ref)
                .is_some_and(|actor| actor.hot.status == ActorStatus::Runnable);
            if any_woke && still_runnable && !was_runnable {
                self.finish_wake_slot(slot_idx, 0, None);
            }
        }
    }

    /// Runs up to one runnable actor turn on this scheduler shard. Returns `true` if a turn ran.
    /// Stepping from inside a running turn on the same thread is unsupported: the nested
    /// turn panics on `TurnScope::open`.
    pub fn step_one_turn(&mut self, reduction_budget: u32) -> bool {
        self.step_one_turn_with(reduction_budget, None)
    }

    /// Adopts the pool's latest published `CodeServer` when it has changed.
    fn refresh_code_view(&mut self) {
        let Some(publication) = &mut self.code_publication else {
            return;
        };
        let version = publication.coord.version.load(Ordering::Acquire);
        if version != publication.seen {
            self.code_server = publication.coord.latest();
            publication.seen = version;
        }
    }

    /// As [`Self::step_one_turn`], with a custom BEAM callback. Stepping from inside a
    /// running turn on the same thread is unsupported: the nested turn panics on
    /// `TurnScope::open`.
    pub fn step_one_turn_with<'a>(
        &mut self,
        reduction_budget: u32,
        custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> bool {
        self.refresh_code_view();
        self.drain_spawns_and_signals();

        let shard_dir = &self.dir.shards[self.sched_id as usize];
        let Some(slot_idx) = self.run_queue.pop_front() else {
            shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
            shard_dir.stats.idle();
            return false;
        };
        let prev_in_progress = self.in_progress_slot.replace(slot_idx);
        let stepped = self.step_popped_slot_with(slot_idx, reduction_budget, custom_beam);
        self.in_progress_slot = prev_in_progress;
        dreamvm_core_heap::quota::flush_thread_pending_reservations();
        stepped
    }

    fn step_popped_slot_with<'a>(
        &mut self,
        slot_idx: u32,
        reduction_budget: u32,
        custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> bool {
        let shard_stats = &self.dir.shards[self.sched_id as usize].stats;
        // One relaxed load decides whether this turn is timed at all.
        let sampling = self.dir.statistics.sampling();
        let busy_since = (sampling & dreamvm_core_actor::kernel::SAMPLE_WALL_TIME != 0)
            .then(std::time::Instant::now);
        if sampling & dreamvm_core_actor::kernel::SAMPLE_MSACC != 0 {
            dreamvm_core_actor::kernel::msacc_turn::begin();
        }
        shard_stats.begin_turn(self.run_queue.len());
        self.drain_signals_for_slot(slot_idx);
        // A message just drained may follow a code change another scheduler published, such as
        // the code server's reply to a load: the turn must see that code.
        self.refresh_code_view();

        let is_real_clock = self.dir.is_real_time_clock() || self.timer_wheel.has_origin();
        let real_turn_start_ns = if is_real_clock {
            (self.timer_wheel.now().as_nanos() as u64).max(1)
        } else {
            0
        };
        let initial_bif_tick = self.bif_sample_tick;
        let turn_in_ns = self.sample_now_ns();
        let (
            pid,
            outcome,
            self_term,
            monitor_report,
            consumed_reds,
            turn_had_gc,
            turn_recv_count,
            turn_gates_out,
            turn_home_out,
            next_bif_tick,
            turn_elapsed_ns,
            slice_overrun_ns,
        ) = {
            let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) else {
                let _ = dreamvm_core_actor::kernel::msacc_turn::finish();
                let shard_dir = &self.dir.shards[self.sched_id as usize];
                shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
                shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
                return false;
            };
            if actor.hot.status != ActorStatus::Runnable {
                let _ = dreamvm_core_actor::kernel::msacc_turn::finish();
                let shard_dir = &self.dir.shards[self.sched_id as usize];
                shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
                shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
                return false;
            }
            // A runnable process entering a turn is no longer hibernating.
            if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                cold.hibernated = None;
            }
            // A process bound to an offline scheduler waits for it, as on OTP; unbound
            // ones keep running because a pid names its scheduler. One that a purge keeps
            // from moving to its own scheduler runs here meanwhile.
            if self.sched_id != 0
                && actor.exec.cold_suspended.as_ref().is_some_and(|cold| {
                    cold.bound_scheduler != 0
                        && (cold.bound_scheduler == self.sched_id + 1
                            || !self.code_server.is_purging())
                })
                && usize::from(self.sched_id) >= self.dir.online_schedulers()
            {
                self.offline_bound.push(slot_idx);
                let _ = dreamvm_core_actor::kernel::msacc_turn::finish();
                let shard_dir = &self.dir.shards[self.sched_id as usize];
                shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
                shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
                return false;
            }
            let pid = actor.hot.pid;
            let actor_gates = actor.hot.gates;
            let home_tag_u8 = actor.hot.home_tag as u8;
            let is_beam_turn = matches!(actor.exec.home, ExecutionHome::Beam(_));
            let prev_unread = if is_beam_turn {
                actor.exec.mailbox.unread_len(actor.hot.msg_head)
            } else {
                0
            };
            if let Some(Some(ps)) = self.slot_arcs.get(slot_idx as usize) {
                ps.transition_wait_bucket(dreamvm_core_actor::WaitBucket::Executing, turn_in_ns);
            } else if let Some(ps) = self.dir.shards[self.sched_id as usize].slot_arc(slot_idx) {
                ps.transition_wait_bucket(dreamvm_core_actor::WaitBucket::Executing, turn_in_ns);
            }
            self.local_flight_ring.record_local(
                &mut self.flight_seq,
                self.sched_id,
                pid,
                home_tag_u8,
                dreamvm_core_actor::DescheduleReason::None,
                FlightKind::SchedIn,
                reduction_budget,
                actor.hot.pc as u64,
                turn_in_ns,
            );
            if (actor_gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                && !Arc::ptr_eq(&self.local_flight_ring, &self.flight_ring)
            {
                self.flight_ring.record(
                    self.sched_id,
                    pid,
                    home_tag_u8,
                    FlightKind::SchedIn,
                    reduction_budget,
                    actor.hot.pc as u64,
                );
            }
            // `erts_schedule` takes what the signals and system tasks handled
            // since the last turn cost out of this slice, so they count toward the
            // process's reductions too.
            let (reds, past) = bill_between_turns(actor, reduction_budget);
            actor.hot.reds = reds;
            if past != 0 {
                let cold = actor.cold_mut();
                cold.reductions_overdraft = cold.reductions_overdraft.saturating_add(past);
            }
            if (actor_gates & gate_bits::TRACE_RUNNING) != 0 {
                for (tracer, payload, has_sched) in sched_traces(
                    actor,
                    &self.code_server,
                    &self.atoms,
                    "in",
                    dreamvm_core_actor::actor_trace_flags::TF_SCHED_MASK,
                    false,
                ) {
                    send_trace_with_sched(
                        &self.dir,
                        &self.code_server,
                        &self.atoms,
                        tracer,
                        pid,
                        payload,
                        Some(has_sched),
                    );
                }
            }
            flush_receive_traces(actor, &self.dir, &self.code_server, &self.atoms);
            // `call_time` excludes the time a call-traced process is not running
            // (`erts_schedule_time_break`, erl_process.c).
            if (actor_gates & gate_bits::TRACE_CALLS) != 0
                && let Some(cold) = actor.exec.cold_suspended.as_deref_mut()
            {
                crate::trace_ops::schedule_time_break(cold, &self.code_server, pid, true);
            }
            self.outbox.clear();
            self.turn_events.clear();
            // Native sends the turn makes join its events in order (`turn_signals`);
            // the turn closes, before its events are dispatched, when this block ends.
            let _turn_scope = dreamvm_core_bif::turn_signals::TurnScope::open();
            let mut self_term: Option<DetachedTerm> = None;
            let prev_gc_count = actor.exec.heap.gc_count;
            // One relaxed load decides whether a system monitor watches this turn.
            let monitored = self.dir.monitor_flags.get()
                & dreamvm_core_actor::trace_registry::MONITOR_TURN_MASK;
            let scheduled_in = if monitored != 0 {
                begin_monitored(&self.dir, monitored, &mut actor.exec.mailbox);
                (monitored & dreamvm_core_actor::trace_registry::MONITOR_LONG_SCHEDULE != 0).then(
                    || {
                        let in_mfa = (!never_ran(actor, &self.code_server))
                            .then(|| current_mfa(actor, &self.code_server))
                            .flatten();
                        (schedule_clock_ms(), in_mfa)
                    },
                )
            } else {
                None
            };

            // A snapshot that holds every module this turn's code view can run, published
            // here if one loaded since the last publication; otherwise the newest one, for
            // areas freed since the last turn.
            let heap = &mut actor.exec.heap;
            if heap.lit.version() < self.code_server.literal_version() {
                heap.adopt_literals(&self.code_server.global_literals());
            } else {
                heap.refresh_literals(self.code_server.literal_pool());
            }

            let active_beam_loaded = match &actor.exec.home {
                ExecutionHome::Beam(beam) => {
                    self.code_server.get_by_id(beam.active_mod_id).is_some()
                }
                _ => false,
            };
            let bif_turn_guard = is_real_clock
                .then(|| crate::beam_ops::enter_real_turn_bif_sampling(initial_bif_tick));
            let outcome = if active_beam_loaded
                && (actor.hot.gates & gate_bits::JIT_EXCLUDE) == 0
                // Every process's calls hit `meta` and `call_count` breakpoints at
                // interpreter call seams only.
                && !self.code_server.has_every_process_breakpoints()
                && !self.dir.causal_contexts.has_ingress_rules()
                && let Some(runner) = custom_beam
            {
                runner(
                    actor,
                    &self.code_server,
                    &self.atoms,
                    &self.dir,
                    &mut self.xregs,
                    &mut self.fregs,
                    &mut self.timer_wheel,
                    &mut self.outbox,
                    &mut self.turn_events,
                    &mut self_term,
                    self.default_young_cap,
                    self.default_old_cap,
                )
            } else {
                match &mut actor.exec.home {
                    ExecutionHome::Beam(_) => {
                        if (actor.hot.gates & gate_bits::STATE_LINEAGE) != 0 {
                            let pre_digest = crate::provenance::digest_actor_beam_state(actor);
                            actor
                                .exec
                                .cold_suspended
                                .get_or_insert_with(
                                    dreamvm_core_actor::ColdSuspendedState::new_empty,
                                )
                                .state_lineage
                                .get_or_insert_with(|| {
                                    Box::new(dreamvm_core_actor::StateLineageRing::new())
                                })
                                .seed_baseline_if_unset(pre_digest);
                        }
                        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                            unreachable!()
                        };
                        let x_window = self.xregs.load(&actor.hot.x, &actor.exec.x_ext);

                        let active_mod: &CodeModule =
                            if (actor.hot.gates & gate_bits::DEBUG_BREAK) != 0 {
                                self.code_server
                                    .instrumented_ref_for_mod_id(beam.active_mod_id)
                                    .or_else(|| self.code_server.get_by_id(beam.active_mod_id))
                                    .unwrap_or(&beam.module)
                            } else {
                                self.code_server
                                    .get_by_id(beam.active_mod_id)
                                    .unwrap_or(&beam.module)
                            };
                        let mut active_id = beam.active_mod_id;

                        let mut env = InterpTurnEnv {
                            raising_bif: None,
                            self_pid: pid,
                            regs: self.xregs.regs(),
                            x_window,
                            fregs: &mut self.fregs,
                            pc: &mut actor.hot.pc,
                            reductions_left: &mut actor.hot.reds,
                            msg_head: &mut actor.hot.msg_head,
                            save_cursor: &mut actor.hot.save_cursor,
                            heap: &mut actor.exec.heap,
                            gc_reductions: &mut actor.exec.gc_reductions,
                            mailbox: &mut actor.exec.mailbox,
                            cold_suspended: &mut actor.exec.cold_suspended,
                            call_frames: &mut beam.call_frames,
                            catch_frames: &mut beam.catch_frames,
                            saved_words: &mut beam.saved_words,
                            young_stack_watermark: &mut beam.young_stack_watermark,
                            ic_table: &mut beam.ic_table,
                            module: active_mod,
                            active_mod_id: &mut active_id,
                            code_server: Some(&self.code_server),
                            atoms: Some(&self.atoms),
                            timer_wheel: &mut self.timer_wheel,
                            outbox: &mut self.outbox,
                        };
                        let mut kctx = KernelTurnCtx {
                            dir: &self.dir,
                            gates: &mut actor.hot.gates,
                            trap_exit: &mut actor.hot.trap_exit,
                            links: &mut actor.exec.links,
                            monitored_by: &actor.exec.monitors,
                            events: &mut self.turn_events,
                            terminate_self: None,
                            default_young_cap: self.default_young_cap,
                            default_old_cap: self.default_old_cap,
                            total_reds_base: actor.hot.total_reds,
                            turn_budget: reduction_budget,
                            answering_for_rust_home: false,
                        };
                        let out = run_turn_with_kernel(&mut env, Some(&mut kctx));
                        let x_window = env.x_window;
                        self_term = kctx.terminate_self;
                        beam.active_mod_id = active_id;
                        if let Some(cur_arc) = self.code_server.get_arc_by_id(active_id)
                            && !Arc::ptr_eq(&beam.module, cur_arc)
                        {
                            beam.module = Arc::clone(cur_arc);
                        }
                        self.xregs
                            .save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                        actor.hot.y_top = beam.saved_words.len() as u32;
                        if (actor.hot.gates & gate_bits::STATE_LINEAGE) != 0
                            && !matches!(
                                out.view(),
                                TurnOutcomeView::Fault(_) | TurnOutcomeView::Completed(_)
                            )
                        {
                            let post_digest = crate::provenance::digest_actor_beam_state(actor);
                            let lineage_ts_ns =
                                self.timer_wheel.current_ms.saturating_mul(1_000_000);
                            if let Some(lin) = actor
                                .exec
                                .cold_suspended
                                .as_mut()
                                .and_then(|c| c.state_lineage.as_mut())
                                && lin.pending_msg_hash != 0
                            {
                                let _ = lin.record_if_changed(None, post_digest, lineage_ts_ns);
                                lin.pending_msg_hash = 0;
                            }
                        }
                        out
                    }
                    ExecutionHome::RustAsync(body) => {
                        let mut ctx = AsyncTurnCtx {
                            pid,
                            reply_alias_token: actor.hot.reply_alias_token,
                            msg_head: &mut actor.hot.msg_head,
                            save_cursor: &mut actor.hot.save_cursor,
                            mailbox: &mut actor.exec.mailbox,
                            heap: &mut actor.exec.heap,
                            timer_wheel: &mut self.timer_wheel,
                            outbox: &mut self.outbox,
                        };
                        match body.poll_turn(&mut ctx) {
                            AsyncPoll::Ready(val) => TurnOutcome::completed(val),
                            AsyncPoll::Yield => TurnOutcome::YIELD,
                            AsyncPoll::WaitRecv => {
                                if actor.exec.mailbox.has_unread(actor.hot.msg_head) {
                                    TurnOutcome::YIELD
                                } else {
                                    TurnOutcome::WAITING_RECV
                                }
                            }
                            AsyncPoll::WaitTimerMs(ms) => {
                                let tok = self.timer_wheel.schedule(ms, pid.0);
                                TurnOutcome::waiting_timer(tok.0)
                            }
                            AsyncPoll::Fault(code) => TurnOutcome::fault(code),
                        }
                    }
                    _ => {
                        let mut scratch = PolyglotTurnScratch {
                            xregs: &mut self.xregs,
                            fregs: &mut self.fregs,
                            outbox: &mut self.outbox,
                            default_young_cap: self.default_young_cap,
                            default_old_cap: self.default_old_cap,
                        };
                        poll_polyglot_home_turn(
                            self.sched_id,
                            actor,
                            &self.code_server,
                            &self.atoms,
                            &self.dir,
                            &mut self.timer_wheel,
                            &mut self.turn_events,
                            &self.flight_ring,
                            &self.local_flight_ring,
                            &mut self.flight_seq,
                            turn_in_ns,
                            &mut self_term,
                            &mut scratch,
                        )
                    }
                }
            };
            let (next_bif_tick, last_bif_info) = match bif_turn_guard {
                Some(guard) => guard.finish(),
                None => (initial_bif_tick, None),
            };
            let turn_elapsed_ns = if is_real_clock {
                (self.timer_wheel.now().as_nanos() as u64).saturating_sub(real_turn_start_ns)
            } else {
                0
            };
            let slice_overrun_ns = (is_real_clock
                && turn_elapsed_ns > dreamvm_core_bif::registry::SLICE_OVERRUN_THRESHOLD_NS)
                .then_some(turn_elapsed_ns);
            // An overrun is reported, never billed: reductions do not depend on host timing.
            if let Some(overrun_ns) = slice_overrun_ns {
                let had_reds_left = actor.hot.reds > 0;
                if let Some((last_slot, already_counted)) = last_bif_info
                    && let Some(warn) =
                        dreamvm_core_bif::registry::CoreBifRegistry::record_turn_slice_overrun(
                            last_slot,
                            overrun_ns,
                            had_reds_left,
                            !already_counted,
                        )
                {
                    crate::beam_ops::emit_fairness_warning(&warn);
                }
            }

            let monitor_report = (monitored != 0).then(|| {
                let mut report = end_monitored(monitored, &mut actor.exec.mailbox);
                report.long_schedule = scheduled_in.and_then(|(since, in_mfa)| {
                    let ms = schedule_clock_ms().saturating_sub(since);
                    let limit = self.dir.monitor_flags.limits().long_schedule;
                    (limit != 0 && ms > limit).then(|| {
                        // A process that exits schedules out of no function.
                        let exited = matches!(
                            outcome.view(),
                            TurnOutcomeView::Completed(_) | TurnOutcomeView::Fault(_)
                        );
                        let out_mfa = (!exited)
                            .then(|| current_mfa(actor, &self.code_server))
                            .flatten();
                        (ms, [in_mfa, out_mfa])
                    })
                });
                report
            });
            actor.bill_unpaid_collections();
            let consumed = reduction_budget
                .saturating_sub(actor.hot.reds)
                .saturating_sub(actor.take_virtual_reds());
            let consumed = consumed.saturating_add(
                u32::try_from(actor.take_reductions_overdraft()).unwrap_or(u32::MAX),
            );
            actor.hot.total_reds = actor.hot.total_reds.saturating_add(consumed as u64);
            self.dir.shards[self.sched_id as usize]
                .stats
                .record_turn_slice(consumed, busy_since.map(|since| since.elapsed()));
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            if (actor.hot.gates & gate_bits::TRACE_CALLS) != 0
                && let Some(cold) = actor.exec.cold_suspended.as_deref_mut()
            {
                crate::trace_ops::schedule_time_break(cold, &self.code_server, pid, false);
            }
            let turn_had_gc = if actor.exec.heap.gc_count > prev_gc_count {
                Some(u64::from(actor.exec.heap.gc_count))
            } else {
                None
            };
            let turn_recv_count = if is_beam_turn {
                let post_unread = actor.exec.mailbox.unread_len(actor.hot.msg_head);
                prev_unread.saturating_sub(post_unread) as u64
            } else {
                0
            };
            let turn_gates_out = actor.hot.gates;
            let turn_home_out = actor.hot.home_tag as u8;
            (
                pid,
                outcome,
                self_term,
                monitor_report,
                consumed,
                turn_had_gc,
                turn_recv_count,
                turn_gates_out,
                turn_home_out,
                next_bif_tick,
                turn_elapsed_ns,
                slice_overrun_ns,
            )
        };
        self.bif_sample_tick = next_bif_tick;
        self.last_turn_elapsed_ns = turn_elapsed_ns;
        if let Some(overrun_ns) = slice_overrun_ns {
            let overrun_us = overrun_ns / 1_000;
            self.local_flight_ring.record_local(
                &mut self.flight_seq,
                self.sched_id,
                pid,
                turn_home_out,
                dreamvm_core_actor::DescheduleReason::Preempt,
                FlightKind::SliceOverrun,
                consumed_reds,
                overrun_us,
                self.cached_now_ns,
            );
            if !Arc::ptr_eq(&self.local_flight_ring, &self.flight_ring) {
                self.flight_ring.record_with_reason(
                    self.sched_id,
                    pid,
                    turn_home_out,
                    dreamvm_core_actor::DescheduleReason::Preempt,
                    FlightKind::SliceOverrun,
                    consumed_reds,
                    overrun_us,
                );
            }
        }
        let has_detailed_recvs = self
            .turn_events
            .iter()
            .any(|e| matches!(e, KernelTurnEvent::MessageReceived { .. }));
        if turn_recv_count > 0 && !has_detailed_recvs {
            self.record_flight_event(
                turn_gates_out,
                pid,
                turn_home_out,
                dreamvm_core_actor::DescheduleReason::None,
                FlightKind::Recv,
                consumed_reds,
                turn_recv_count,
            );
        }
        if let Some(gc_total) = turn_had_gc {
            self.record_flight_event(
                turn_gates_out,
                pid,
                turn_home_out,
                dreamvm_core_actor::DescheduleReason::None,
                FlightKind::Gc,
                consumed_reds,
                gc_total,
            );
        }
        if outcome.kind == dreamvm_core_actor::TurnKind::Trap
            && outcome.payload == crate::beam_ops::DIRTY_NIF_WAIT_TRAP
        {
            self.record_flight_event(
                turn_gates_out,
                pid,
                turn_home_out,
                dreamvm_core_actor::DescheduleReason::None,
                FlightKind::Dirty,
                consumed_reds,
                outcome.payload,
            );
        }

        // Flush any legacy `outbox` messages emitted by `AsyncTurnCtx::send`.
        if !self.outbox.is_empty() {
            let mut legacy_msgs = core::mem::take(&mut self.outbox);
            for m in legacy_msgs.drain(..) {
                let det = if let Some(Some(sender)) = self.slots.get_mut(slot_idx as usize) {
                    match detach_quota_bounded(&mut sender.exec.heap, m.payload, false) {
                        Ok(det) => det,
                        Err(TermTooLarge) => continue,
                    }
                } else {
                    DetachedTerm::immediate(m.payload)
                };
                self.route_signal(
                    m.target_pid,
                    SignalEnvelope::Message {
                        from: m.from_pid,
                        payload: det,
                    },
                );
            }
            self.outbox = legacy_msgs;
        }

        // Collections the turn made after its last queued trace event: their
        // trace events follow it (a trace event queued later took the earlier
        // ones along), and lead a turn that queued none.
        let gc_traces = match self.slots.get_mut(slot_idx as usize) {
            Some(Some(actor)) => actor
                .exec
                .cold_suspended
                .as_mut()
                .map_or_else(Vec::new, |cold| {
                    crate::trace_ops::take_gc_traces(cold, &self.atoms, pid)
                }),
            _ => Vec::new(),
        };
        let mut events = core::mem::take(&mut self.turn_events);
        if !gc_traces.is_empty() {
            let at = events
                .iter()
                .rposition(|e| matches!(e, KernelTurnEvent::TraceDeliver { .. }))
                .map_or(0, |i| i + 1);
            events.splice(
                at..at,
                gc_traces
                    .into_iter()
                    .map(
                        |(tracer, payload, has_scheduler_id)| KernelTurnEvent::TraceDeliver {
                            tracer,
                            payload,
                            has_scheduler_id: Some(has_scheduler_id),
                        },
                    ),
            );
        }

        // The collector hears of areas this turn retired before anyone hears of the
        // turn's results, as OTP queues the notice inside the retiring BIF.
        self.notify_literal_area_collector(pid);
        // Enqueue children spawned during this turn ahead of local receivers woken by
        // subsequent sends in the same turn, preserving causal `spawn -> send` order.
        self.drain_pending_spawns();
        // Flush ordered `KernelTurnEvent`s BEFORE actor exit signals so causal FIFO holds!
        for ev in events.drain(..) {
            self.dispatch_turn_event(slot_idx, pid, ev);
        }
        self.turn_events = events;
        if let Some(report) = monitor_report {
            send_monitor_report(&self.dir, &self.atoms, pid, report);
        }

        if !matches!(
            outcome.view(),
            TurnOutcomeView::Completed(_) | TurnOutcomeView::Fault(_)
        ) {
            self.trace_sched_out(slot_idx, pid);
        }
        match outcome.view() {
            TurnOutcomeView::Completed(ret_val) => {
                // Check if this `BeamHome` completion returns into a same-pid Rust continuation!
                let mut resume_events = Vec::new();
                let resumed = if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    let mut scratch = PolyglotTurnScratch {
                        xregs: &mut self.xregs,
                        fregs: &mut self.fregs,
                        outbox: &mut self.outbox,
                        default_young_cap: self.default_young_cap,
                        default_old_cap: self.default_old_cap,
                    };
                    try_resume_suspended_continuation(
                        self.sched_id,
                        actor,
                        false,
                        ret_val.0,
                        &self.code_server,
                        &self.atoms,
                        &self.dir,
                        &mut self.timer_wheel,
                        &mut resume_events,
                        &self.flight_ring,
                        &self.local_flight_ring,
                        &mut self.flight_seq,
                        turn_in_ns,
                        &mut scratch,
                    )
                } else {
                    false
                };
                if resumed {
                    let out_ns = self.sample_now_ns();
                    self.record_flight_event(
                        turn_gates_out,
                        pid,
                        turn_home_out,
                        dreamvm_core_actor::DescheduleReason::Yield,
                        FlightKind::SchedOut,
                        consumed_reds,
                        outcome.kind as u64,
                    );
                    self.transition_slot_wait(
                        slot_idx,
                        dreamvm_core_actor::WaitBucket::RunQueueWait,
                        out_ns,
                    );
                    for ev in resume_events {
                        self.dispatch_turn_event(slot_idx, pid, ev);
                    }
                    self.trace_sched_out(slot_idx, pid);
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        actor.hot.status = ActorStatus::Runnable;
                    }
                    self.run_queue.push_back(slot_idx);
                    let shard_dir = &self.dir.shards[self.sched_id as usize];
                    shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
                    shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
                    return true;
                }

                let (normal_ret, quota_killed) =
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        match detach_quota_bounded(&mut actor.exec.heap, ret_val, false) {
                            Ok(det) => (Some(det), false),
                            Err(TermTooLarge) => (None, true),
                        }
                    } else {
                        (Some(DetachedTerm::immediate(ret_val)), false)
                    };
                self.record_flight_event(
                    turn_gates_out,
                    pid,
                    turn_home_out,
                    dreamvm_core_actor::DescheduleReason::Exited,
                    FlightKind::SchedOut,
                    consumed_reds,
                    outcome.kind as u64,
                );
                if quota_killed {
                    let killed = DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed));
                    self.terminate_actor(
                        slot_idx,
                        true,
                        None,
                        Some((ATOM_EXIT, killed.clone())),
                        killed,
                    );
                } else {
                    self.terminate_actor(
                        slot_idx,
                        true,
                        normal_ret,
                        None,
                        DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
                    );
                }
            }
            TurnOutcomeView::Fault(code) => {
                if self_term.is_none() {
                    let mut resume_events = Vec::new();
                    let resumed = if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        let mut scratch = PolyglotTurnScratch {
                            xregs: &mut self.xregs,
                            fregs: &mut self.fregs,
                            outbox: &mut self.outbox,
                            default_young_cap: self.default_young_cap,
                            default_old_cap: self.default_old_cap,
                        };
                        try_resume_suspended_continuation(
                            self.sched_id,
                            actor,
                            true,
                            code as u64,
                            &self.code_server,
                            &self.atoms,
                            &self.dir,
                            &mut self.timer_wheel,
                            &mut resume_events,
                            &self.flight_ring,
                            &self.local_flight_ring,
                            &mut self.flight_seq,
                            turn_in_ns,
                            &mut scratch,
                        )
                    } else {
                        false
                    };
                    if resumed {
                        let out_ns = self.sample_now_ns();
                        self.record_flight_event(
                            turn_gates_out,
                            pid,
                            turn_home_out,
                            dreamvm_core_actor::DescheduleReason::Yield,
                            FlightKind::SchedOut,
                            consumed_reds,
                            outcome.kind as u64,
                        );
                        self.transition_slot_wait(
                            slot_idx,
                            dreamvm_core_actor::WaitBucket::RunQueueWait,
                            out_ns,
                        );
                        for ev in resume_events {
                            self.dispatch_turn_event(slot_idx, pid, ev);
                        }
                        self.trace_sched_out(slot_idx, pid);
                        if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                            actor.hot.status = ActorStatus::Runnable;
                        }
                        self.run_queue.push_back(slot_idx);
                        let shard_dir = &self.dir.shards[self.sched_id as usize];
                        shard_dir
                            .set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
                        shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
                        return true;
                    }
                }
                self.record_flight_event(
                    turn_gates_out,
                    pid,
                    turn_home_out,
                    dreamvm_core_actor::DescheduleReason::Exited,
                    FlightKind::SchedOut,
                    consumed_reds,
                    outcome.kind as u64,
                );

                let (uncaught_exc, exit_reason) = if let Some(explicit) = self_term {
                    (Some((ATOM_EXIT, explicit.clone())), explicit)
                } else if code == FAULT_MAX_HEAP_KILLED {
                    self.report_max_heap_size_reached(slot_idx);
                    let k = DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed));
                    (Some((ATOM_EXIT, k.clone())), k)
                } else if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    // Inside an isolate the reason's copies must fit in what its quota
                    // has left. A reason that does not is refused like any other
                    // allocation past the quota, and the process is killed. Without a
                    // quota the copy is unbounded, as in OTP.
                    let quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
                    let budget = || {
                        quota.as_ref().map_or(usize::MAX, |acct| {
                            acct.remaining_total_bytes() / size_of::<RawWord>()
                        })
                    };
                    // Account for the base exit reason, any watched result record copy,
                    // and every link/monitor recipient copy that `terminate_actor` clones.
                    let exit_copies =
                        1 + usize::from(self.results.as_ref().is_some_and(|r| {
                            r.lock().unwrap_or_else(|e| e.into_inner()).is_watched(pid)
                        })) + actor.exec.links.len()
                            + actor.exec.monitors.len();
                    match detach_fault_reasons(actor, &self.atoms, code, budget, exit_copies) {
                        Ok(reasons) => reasons,
                        Err(TermTooLarge) => {
                            if let Some(acct) = &quota {
                                acct.record_total_bytes_refusal(
                                    acct.remaining_total_bytes() + size_of::<RawWord>(),
                                    acct.total_live_bytes(),
                                );
                            }
                            let k = DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed));
                            (Some((ATOM_EXIT, k.clone())), k)
                        }
                    }
                } else {
                    (None, DetachedTerm::immediate(RawWord::small(code as i64)))
                };
                // `terminate_proc` (`beam_common.c`) logs an uncaught error or throw,
                // never an exit.
                if matches!(uncaught_exc, Some((class, _)) if class == ATOM_ERROR || class == ATOM_THROW)
                {
                    self.report_uncaught_exception(slot_idx, &exit_reason);
                }
                self.terminate_actor(slot_idx, true, None, uncaught_exc, exit_reason);
            }
            TurnOutcomeView::Yield => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    actor.hot.status = ActorStatus::Runnable;
                }
                if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                    self.sync_pid_slot_telemetry(actor, slot_idx);
                }
                // A process this turn spawned is runnable from the spawn, as in OTP, so it
                // queues ahead of the process that yields (`erlang:yield/0`, or a used-up
                // reduction budget).
                self.drain_pending_spawns();
                if let Some(dest) = self.bound_elsewhere(slot_idx) {
                    self.emigrate(slot_idx, dest);
                } else {
                    self.run_queue.push_back(slot_idx);
                    if self.is_offline() {
                        self.evacuate_offline_run_queue();
                    }
                }
            }
            TurnOutcomeView::Trap => {
                if let Some(halt_code) =
                    dreamvm_core_code::unpack_halt_trap_payload(outcome.payload)
                {
                    self.halt_status = Some(halt_code);
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        actor.hot.status = ActorStatus::WaitingRecv;
                    }
                } else if let Some(autoload_mod) =
                    dreamvm_core_code::unpack_autoload_trap_payload(outcome.payload)
                {
                    self.park_on_code_op(slot_idx);
                    self.autoload_waiters.push((autoload_mod, slot_idx));
                } else if let Some(lbin_mod) =
                    dreamvm_core_code::unpack_load_binary_trap_payload(outcome.payload)
                {
                    self.park_on_code_op(slot_idx);
                    self.load_binary_waiters.push((lbin_mod, slot_idx));
                } else if outcome.payload == crate::beam_ops::DIRTY_NIF_WAIT_TRAP {
                    // `DirtyNifDone` wakes a parked caller; a job that finished during
                    // the parking turn left its completion for this check.
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        let done = actor
                            .exec
                            .cold_suspended
                            .as_mut()
                            .is_some_and(|c| core::mem::take(&mut c.dirty_nif_done));
                        if done {
                            if let Some(c) = actor.exec.cold_suspended.as_mut() {
                                c.parked_on_internal_wait = false;
                                if core::mem::take(&mut c.parked_on_dirty_nif) {
                                    self.dir.shards[self.sched_id as usize].dec_dirty_waiters();
                                }
                            }
                            actor.hot.status = ActorStatus::Runnable;
                            self.run_queue.push_back(slot_idx);
                        } else {
                            let cold = ensure_cold_state(&mut actor.exec.cold_suspended);
                            cold.parked_on_internal_wait = true;
                            if !core::mem::replace(&mut cold.parked_on_dirty_nif, true) {
                                self.dir.shards[self.sched_id as usize].inc_dirty_waiters();
                            }
                            actor.hot.status = ActorStatus::WaitingRecv;
                        }
                    }
                    if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                        self.sync_pid_slot_telemetry(actor, slot_idx);
                    }
                } else if matches!(
                    outcome.payload,
                    PROCESS_INFO_WAIT_TRAP | PORT_CONTROL_WAIT_TRAP
                ) {
                    // The reply's fold makes the process runnable again; a reply
                    // folded already leaves it runnable now.
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        let answered = actor.exec.cold_suspended.as_ref().is_some_and(|c| match &c
                            .port_control_wait
                        {
                            Some(wait) if outcome.payload == PORT_CONTROL_WAIT_TRAP => {
                                wait.reply.is_some()
                            }
                            _ => c.process_info_reply.is_some(),
                        });
                        if answered {
                            if let Some(c) = actor.exec.cold_suspended.as_mut() {
                                c.parked_on_internal_wait = false;
                            }
                            actor.hot.status = ActorStatus::Runnable;
                            self.run_queue.push_back(slot_idx);
                        } else {
                            ensure_cold_state(&mut actor.exec.cold_suspended)
                                .parked_on_internal_wait = true;
                            actor.hot.status = ActorStatus::WaitingRecv;
                        }
                    }
                    if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                        self.sync_pid_slot_telemetry(actor, slot_idx);
                    }
                } else if let Some(wait_mod) =
                    dreamvm_core_code::unpack_on_load_trap_payload(outcome.payload)
                    && self.code_server.has_pending_on_load(wait_mod)
                {
                    self.park_on_code_op(slot_idx);
                    self.on_load_waiters.push((wait_mod, slot_idx));
                } else if let Some(hit_line) =
                    dreamvm_core_code::unpack_cow_debug_break_trap_payload(outcome.payload)
                {
                    let now_ms = self.timer_wheel.current_ms;
                    // One observation of the registration serves both the lease holder and
                    // the notification recipient.
                    let debugger = self.code_server.debugger.registered();
                    let holder = debugger.map_or(pid, |(d, _)| d);
                    let lease_id = self.dir.debug_freezes.register_lease(
                        dreamvm_core_actor::FreezeScope::Process,
                        holder,
                        vec![pid],
                        now_ms,
                        dreamvm_core_actor::DEFAULT_FREEZE_LEASE_MS,
                    );
                    let suspender = crate::dream_debug::lease_suspender_word(lease_id);
                    let mut hit_mfa: Option<(u32, u32, u8)> = None;
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        if let ExecutionHome::Beam(ref beam) = actor.exec.home {
                            let cur_pc = actor.hot.pc;
                            let mod_id = beam.active_mod_id;
                            let m = self.code_server.get_by_id(mod_id).unwrap_or(&beam.module);
                            hit_mfa = m
                                .function_containing_pc(cur_pc)
                                .map(|f| (m.name_atom, f.fun_atom, f.arity));
                            ensure_cold_state(&mut actor.exec.cold_suspended).cow_step_skip =
                                Some((mod_id, cur_pc));
                        }
                        let _ = fold_signal_into_actor(
                            actor,
                            SignalEnvelope::Suspend(dreamvm_core_actor::SuspendSignal::Monitor {
                                suspender,
                            }),
                            &self.dir,
                            &mut self.timer_wheel,
                        );
                    }
                    if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                        self.sync_pid_slot_telemetry(actor, slot_idx);
                    }
                    if let (Some((dbg_pid, _)), Some((m_a, f_a, ar))) = (debugger, hit_mfa)
                        && dbg_pid != pid
                        && self.dir.is_alive(dbg_pid)
                    {
                        let mut scratch = dreamvm_core_heap::RegionOwner::with_capacity(32, 8);
                        // The lease id is an unsigned 64-bit counter: encode it exactly.
                        let lease_w = scratch
                            .with_heap_mut(|h| dreamvm_core_heap::bigint::from_u64(h, lease_id))
                            .map_or(RawWord::small(0), |(w, _)| w);
                        let mfa_base = scratch.alloc_young(4);
                        scratch.young[mfa_base] = RawWord::tuple_header(3);
                        scratch.young[mfa_base + 1] = RawWord::atom(m_a);
                        scratch.young[mfa_base + 2] = RawWord::atom(f_a);
                        scratch.young[mfa_base + 3] = RawWord::small(i64::from(ar));
                        let mfa_w = RawWord::direct(
                            dreamvm_core_word::TAG_TUPLE,
                            dreamvm_core_word::SPACE_YOUNG,
                            mfa_base,
                        );
                        let ev_base = scratch.alloc_young(6);
                        scratch.young[ev_base] = RawWord::tuple_header(5);
                        scratch.young[ev_base + 1] =
                            RawWord::atom(self.atoms.intern("dreamvm_breakpoint_hit"));
                        scratch.young[ev_base + 2] = pid;
                        scratch.young[ev_base + 3] = mfa_w;
                        scratch.young[ev_base + 4] = RawWord::small(i64::from(hit_line));
                        scratch.young[ev_base + 5] = lease_w;
                        let ev_w = RawWord::direct(
                            dreamvm_core_word::TAG_TUPLE,
                            dreamvm_core_word::SPACE_YOUNG,
                            ev_base,
                        );
                        let det = DetachedTerm::from_owner(&mut scratch, ev_w);
                        self.route_signal(
                            dbg_pid,
                            SignalEnvelope::Message {
                                from: pid,
                                payload: det,
                            },
                        );
                    }
                } else {
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                        actor.hot.status = ActorStatus::Runnable;
                    }
                    if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                        self.sync_pid_slot_telemetry(actor, slot_idx);
                    }
                    self.run_queue.push_back(slot_idx);
                }
            }
            TurnOutcomeView::EnterNative => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                    && let Some(staged) = actor
                        .exec
                        .cold_suspended
                        .as_mut()
                        .and_then(|c| c.staged_native_entry.take())
                {
                    let (new_tag, new_home, outcome_slot) = match staged.payload {
                        dreamvm_core_actor::NativeEntryPayload::AsyncFun { factory } => {
                            // The home's framework allocations belong to the invoking
                            // process, as its callback's own do.
                            let origin_slot = self
                                .dir
                                .slot_for_pid(actor.hot.pid)
                                .map_or(0, |s| s.native_origin_slot());
                            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                            let slot = Arc::new(Mutex::new(None));
                            let mut fh =
                                (factory)(actor.hot.pid, Arc::clone(&self.dir), Arc::clone(&slot));
                            fh.outcome_slot = Some(Arc::clone(&slot));
                            (
                                HomeTag::RustAsync,
                                ExecutionHome::RustFuture(fh),
                                Some(slot),
                            )
                        }
                        dreamvm_core_actor::NativeEntryPayload::ReadyHome {
                            home_tag,
                            mut home,
                            outcome_slot,
                        } => {
                            if let ExecutionHome::RustThread(th) = &mut home {
                                th.bridge.attach_scheduler();
                            } else if let ExecutionHome::RustFuture(fh) = &mut home {
                                fh.set_pid(actor.hot.pid);
                            }
                            (home_tag, home, outcome_slot)
                        }
                    };
                    let aux = ((staged.call_site.callee_mfa.0 as u64) << 32)
                        | (staged.call_site.callee_mfa.1 as u64);
                    self.local_flight_ring.record_local(
                        &mut self.flight_seq,
                        self.sched_id,
                        pid,
                        new_tag as u8,
                        dreamvm_core_actor::DescheduleReason::None,
                        FlightKind::BoundaryCross,
                        actor.hot.reds,
                        aux,
                        turn_in_ns,
                    );
                    if (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                        && !Arc::ptr_eq(&self.local_flight_ring, &self.flight_ring)
                    {
                        self.flight_ring.record(
                            self.sched_id,
                            pid,
                            new_tag as u8,
                            FlightKind::BoundaryCross,
                            actor.hot.reds,
                            aux,
                        );
                    }
                    let saved_profile_currents =
                        if let Some(cold) = actor.exec.cold_suspended.as_deref_mut() {
                            crate::trace_ops::settle_and_park_profile_on_enter_native(
                                cold,
                                &mut actor.exec.heap,
                                &self.code_server,
                                pid,
                            )
                        } else {
                            Vec::new_in(OriginAlloc::new())
                        };
                    let return_trace_frames = actor
                        .exec
                        .cold_suspended
                        .as_deref_mut()
                        .map(|c| {
                            core::mem::replace(
                                &mut c.return_trace_frames,
                                Vec::new_in(OriginAlloc::new()),
                            )
                        })
                        .unwrap_or_else(|| Vec::new_in(OriginAlloc::new()));
                    let prev_home = core::mem::replace(&mut actor.exec.home, new_home);
                    if let ExecutionHome::Beam(beam) = prev_home {
                        actor.hot.home_tag = new_tag;
                        actor.hot.gates |= gate_bits::SUSPENDED_CONT;
                        actor.hot.x.fill(RawWord::nil());
                        actor.hot.x_live = 0;
                        actor.exec.x_ext = Vec::new_in(OriginAlloc::new()).into_boxed_slice();
                        actor.cold_mut().caller_frames.push(
                            dreamvm_core_actor::ParkedActivation::Beam(
                                dreamvm_core_actor::ParkedBeamActivation {
                                    beam,
                                    return_trace_frames,
                                    saved_profile_currents,
                                    call_site: staged.call_site,
                                    outcome_slot,
                                },
                            ),
                        );
                    }
                    if let ExecutionHome::RustThread(th) = &mut actor.exec.home
                        && let Some(gate) = th.start_gate.take()
                    {
                        gate.release_go();
                    }
                    actor.hot.status = ActorStatus::Runnable;
                    self.run_queue.push_back(slot_idx);
                } else if self
                    .slots
                    .get(slot_idx as usize)
                    .is_some_and(Option::is_some)
                {
                    // The entry was announced without a staged start: the process has
                    // nowhere to run, so it exits instead of waiting forever.
                    let reason = self.atoms.intern("internal_error");
                    self.terminate_actor(
                        slot_idx,
                        true,
                        None,
                        None,
                        DetachedTerm::immediate(RawWord::atom(reason)),
                    );
                }
                if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                    self.sync_pid_slot_telemetry(actor, slot_idx);
                }
            }
            TurnOutcomeView::WaitingNative => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    actor.hot.status = ActorStatus::WaitingNative;
                }
                if self.profile.is_some()
                    && self.slots.get(slot_idx as usize).is_some_and(|a| {
                        a.as_ref()
                            .is_some_and(|a| a.hot.status != ActorStatus::Runnable)
                    })
                {
                    self.emit_profile_proc(slot_idx, false);
                }
                if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                    self.sync_pid_slot_telemetry(actor, slot_idx);
                }
            }
            TurnOutcomeView::WaitingRecv => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    actor.hot.status = ActorStatus::WaitingRecv;
                    let mut probe_cur = actor.hot.save_cursor;
                    let parked_on_port = actor
                        .exec
                        .cold_suspended
                        .as_ref()
                        .is_some_and(|c| c.parked_on_busy_port);
                    if !parked_on_port
                        && !actor.is_clauseless_beam_wait()
                        && actor
                            .exec
                            .mailbox
                            .peek_at_cursor(actor.hot.msg_head, &mut probe_cur)
                            .is_some()
                    {
                        if let Some(c) = actor.exec.cold_suspended.as_mut() {
                            c.hibernated = None;
                        }
                        actor.hot.status = ActorStatus::Runnable;
                        self.run_queue.push_back(slot_idx);
                    } else if actor.should_compact_parked_beam_slack() {
                        actor.compact_parked_beam_slack();
                    }
                }
                if self.profile.is_some()
                    && self.slots.get(slot_idx as usize).is_some_and(|a| {
                        a.as_ref()
                            .is_some_and(|a| a.hot.status != ActorStatus::Runnable)
                    })
                {
                    self.emit_profile_proc(slot_idx, false);
                }
                if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                    self.sync_pid_slot_telemetry(actor, slot_idx);
                }
            }
            TurnOutcomeView::WaitingTimer(tok_raw) => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                    actor.hot.active_timer = TimerToken(tok_raw);
                    actor.hot.status = ActorStatus::WaitingTimer;
                    let mut probe_cur = actor.hot.save_cursor;
                    if !actor.is_clauseless_beam_wait()
                        && actor
                            .exec
                            .mailbox
                            .peek_at_cursor(actor.hot.msg_head, &mut probe_cur)
                            .is_some()
                    {
                        let _ = self.timer_wheel.cancel(actor.hot.active_timer);
                        actor.hot.active_timer = TimerToken::NONE;
                        actor.hot.status = ActorStatus::Runnable;
                        self.run_queue.push_back(slot_idx);
                    }
                }
                if self.profile.is_some()
                    && self.slots.get(slot_idx as usize).is_some_and(|a| {
                        a.as_ref()
                            .is_some_and(|a| a.hot.status != ActorStatus::Runnable)
                    })
                {
                    self.emit_profile_proc(slot_idx, false);
                }
                if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
                    self.sync_pid_slot_telemetry(actor, slot_idx);
                }
            }
        }
        if !matches!(
            outcome.view(),
            TurnOutcomeView::Completed(_) | TurnOutcomeView::Fault(_)
        ) {
            let out_ns = self.sample_now_ns();
            let post_status = self
                .slots
                .get(slot_idx as usize)
                .and_then(Option::as_ref)
                .map_or(ActorStatus::WaitingRecv, |a| a.hot.status);
            let (reason, bucket) = match outcome.view() {
                TurnOutcomeView::Yield => {
                    let r = if consumed_reds >= (reduction_budget / 2).max(1) {
                        dreamvm_core_actor::DescheduleReason::Preempt
                    } else {
                        dreamvm_core_actor::DescheduleReason::Yield
                    };
                    (r, dreamvm_core_actor::WaitBucket::RunQueueWait)
                }
                TurnOutcomeView::Trap => {
                    if post_status == ActorStatus::Runnable {
                        (
                            dreamvm_core_actor::DescheduleReason::Yield,
                            dreamvm_core_actor::WaitBucket::RunQueueWait,
                        )
                    } else {
                        (
                            dreamvm_core_actor::DescheduleReason::TrapOffload,
                            dreamvm_core_actor::WaitBucket::TrapOffloadWait,
                        )
                    }
                }
                TurnOutcomeView::EnterNative => (
                    dreamvm_core_actor::DescheduleReason::Yield,
                    dreamvm_core_actor::WaitBucket::RunQueueWait,
                ),
                TurnOutcomeView::WaitingNative => {
                    if post_status == ActorStatus::Runnable {
                        (
                            dreamvm_core_actor::DescheduleReason::Yield,
                            dreamvm_core_actor::WaitBucket::RunQueueWait,
                        )
                    } else {
                        (
                            dreamvm_core_actor::DescheduleReason::TrapOffload,
                            dreamvm_core_actor::WaitBucket::TrapOffloadWait,
                        )
                    }
                }
                TurnOutcomeView::WaitingRecv | TurnOutcomeView::WaitingTimer(_) => {
                    if post_status == ActorStatus::Runnable {
                        (
                            dreamvm_core_actor::DescheduleReason::Yield,
                            dreamvm_core_actor::WaitBucket::RunQueueWait,
                        )
                    } else if turn_home_out == dreamvm_core_actor::HomeTag::RustThread as u8
                        || self.is_parked_on_busy_port(slot_idx)
                    {
                        (
                            dreamvm_core_actor::DescheduleReason::TrapOffload,
                            dreamvm_core_actor::WaitBucket::TrapOffloadWait,
                        )
                    } else {
                        (
                            dreamvm_core_actor::DescheduleReason::RecvWait,
                            dreamvm_core_actor::WaitBucket::ReceiveWait,
                        )
                    }
                }
                TurnOutcomeView::Completed(_) | TurnOutcomeView::Fault(_) => (
                    dreamvm_core_actor::DescheduleReason::Exited,
                    dreamvm_core_actor::WaitBucket::Exited,
                ),
            };
            self.record_flight_event(
                turn_gates_out,
                pid,
                turn_home_out,
                reason,
                FlightKind::SchedOut,
                consumed_reds,
                outcome.kind as u64,
            );
            self.transition_slot_wait(slot_idx, bucket, out_ns);
        }
        let shard_dir = &self.dir.shards[self.sched_id as usize];
        shard_dir.set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
        shard_dir.stats.finish_turn_dispatch(self.run_queue.len());
        self.sweep_idle_literal_snapshots();
        true
    }

    /// Whether the process at `slot_idx` waits for a busy port, not for a message.
    fn is_parked_on_busy_port(&self, slot_idx: u32) -> bool {
        self.slots
            .get(slot_idx as usize)
            .and_then(Option::as_ref)
            .and_then(|actor| actor.exec.cold_suspended.as_ref())
            .is_some_and(|cold| cold.parked_on_busy_port)
    }

    fn dispatch_turn_event(&mut self, sender_slot: u32, from_pid: RawWord, ev: KernelTurnEvent) {
        let prev_in_progress = self.in_progress_slot.replace(sender_slot);
        self.dispatch_turn_event_inner(sender_slot, from_pid, ev);
        self.in_progress_slot = prev_in_progress;
    }

    fn dispatch_turn_event_inner(
        &mut self,
        sender_slot: u32,
        from_pid: RawWord,
        ev: KernelTurnEvent,
    ) {
        let sender_gates = self
            .slots
            .get(sender_slot as usize)
            .and_then(|o| o.as_ref())
            .map(|a| (a.hot.gates, a.hot.home_tag as u8))
            .unwrap_or((0, 0));

        match ev {
            KernelTurnEvent::Deferred(signal) => signal(),
            KernelTurnEvent::FlightSend { target, msg_fp32 } => {
                self.record_flight_event(
                    sender_gates.0,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Send,
                    msg_fp32,
                    target.0,
                );
            }
            KernelTurnEvent::MessageReceived { msg_fp32 } => {
                self.record_flight_event(
                    sender_gates.0 | gate_bits::FLIGHT_RING,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Recv,
                    0,
                    u64::from(msg_fp32),
                );
            }
            KernelTurnEvent::Send { target, payload } => {
                let msg_fp32 = if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    crate::provenance::fingerprint_detached_32(&payload)
                } else {
                    0
                };
                self.record_flight_event(
                    sender_gates.0,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Send,
                    msg_fp32,
                    target.0,
                );
                self.route_signal(
                    target,
                    SignalEnvelope::Message {
                        from: from_pid,
                        payload,
                    },
                );
            }
            KernelTurnEvent::HeldSelfSend { target } => {
                // The turn ended before the send was handled; the message leaves the
                // heap now and arrives like any other.
                let Some(Some(actor)) = self.slots.get_mut(sender_slot as usize) else {
                    return;
                };
                let Some(msg) = actor.exec.mailbox.take_self_send() else {
                    return;
                };
                let Ok(payload) = detach_quota_bounded(&mut actor.exec.heap, msg, true) else {
                    return;
                };
                self.dispatch_turn_event(
                    sender_slot,
                    from_pid,
                    KernelTurnEvent::Send { target, payload },
                );
            }
            KernelTurnEvent::TracedSend {
                target,
                payload,
                seq_token,
            } => {
                let msg_fp32 = if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    crate::provenance::fingerprint_detached_32(&payload)
                } else {
                    0
                };
                self.record_flight_event(
                    sender_gates.0,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Send,
                    msg_fp32,
                    target.0,
                );
                self.route_signal(
                    target,
                    SignalEnvelope::TracedMessage {
                        from: from_pid,
                        payload,
                        seq_token,
                    },
                );
            }
            KernelTurnEvent::CausalSend {
                target,
                payload,
                seq_token,
                causal_token,
            } => {
                let msg_fp32 = if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0 {
                    crate::provenance::fingerprint_detached_32(&payload)
                } else {
                    0
                };
                self.record_flight_event(
                    sender_gates.0,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Send,
                    msg_fp32,
                    target.0,
                );
                self.route_signal(
                    target,
                    SignalEnvelope::CausalMessage {
                        from: from_pid,
                        payload,
                        seq_token,
                        causal_token,
                    },
                );
            }
            KernelTurnEvent::CausalAliasSend {
                alias_ref,
                payload,
                priority,
                seq_token,
                causal_token,
            } => {
                if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                    && let Some(dst_pid) = self.dir.alias_owner_pid(alias_ref)
                {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    self.record_flight_event(
                        sender_gates.0,
                        from_pid,
                        sender_gates.1,
                        dreamvm_core_actor::DescheduleReason::None,
                        FlightKind::Send,
                        msg_fp32,
                        dst_pid.0,
                    );
                }
                let _ = self.dir.send_alias_reply_with_seq_and_causal(
                    from_pid,
                    alias_ref,
                    payload,
                    priority,
                    seq_token,
                    causal_token,
                );
            }
            KernelTurnEvent::AliasSend {
                alias_ref,
                payload,
                priority,
            } => {
                if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                    && let Some(dst_pid) = self.dir.alias_owner_pid(alias_ref)
                {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    self.record_flight_event(
                        sender_gates.0,
                        from_pid,
                        sender_gates.1,
                        dreamvm_core_actor::DescheduleReason::None,
                        FlightKind::Send,
                        msg_fp32,
                        dst_pid.0,
                    );
                }
                if let Some((sched, slot_idx, _)) =
                    dreamvm_core_actor::unpack_alias_ref_id(alias_ref)
                    && sched == self.sched_id
                {
                    let mut payload_opt = Some(payload);
                    let mut seq_opt = None;
                    if !self.try_direct_local_alias_reply(
                        slot_idx,
                        alias_ref,
                        &mut payload_opt,
                        priority,
                        &mut seq_opt,
                    ) && let Some(payload) = payload_opt
                    {
                        let sig = SignalEnvelope::AliasReply {
                            from: from_pid,
                            alias_ref,
                            payload,
                            priority_send: priority,
                            seq_token: None,
                        };
                        if let Some(SignalEnvelope::AliasReply {
                            from,
                            alias_ref,
                            payload,
                            priority_send,
                            ..
                        }) = self.try_direct_local_fold(slot_idx, None, sig)
                        {
                            let _ = self.dir.send_alias_reply_ext(
                                from,
                                alias_ref,
                                payload,
                                priority_send,
                            );
                        }
                    }
                } else {
                    let _ = self
                        .dir
                        .send_alias_reply_ext(from_pid, alias_ref, payload, priority);
                }
            }
            KernelTurnEvent::TracedAliasSend {
                alias_ref,
                payload,
                priority,
                seq_token,
            } => {
                if (sender_gates.0 & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                    && let Some(dst_pid) = self.dir.alias_owner_pid(alias_ref)
                {
                    let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                    self.record_flight_event(
                        sender_gates.0,
                        from_pid,
                        sender_gates.1,
                        dreamvm_core_actor::DescheduleReason::None,
                        FlightKind::Send,
                        msg_fp32,
                        dst_pid.0,
                    );
                }
                if let Some((sched, slot_idx, _)) =
                    dreamvm_core_actor::unpack_alias_ref_id(alias_ref)
                    && sched == self.sched_id
                {
                    let mut payload_opt = Some(payload);
                    let mut seq_opt = Some(seq_token);
                    if !self.try_direct_local_alias_reply(
                        slot_idx,
                        alias_ref,
                        &mut payload_opt,
                        priority,
                        &mut seq_opt,
                    ) && let Some(payload) = payload_opt
                    {
                        let sig = SignalEnvelope::AliasReply {
                            from: from_pid,
                            alias_ref,
                            payload,
                            priority_send: priority,
                            seq_token: seq_opt,
                        };
                        if let Some(SignalEnvelope::AliasReply {
                            from,
                            alias_ref,
                            payload,
                            priority_send,
                            seq_token,
                        }) = self.try_direct_local_fold(slot_idx, None, sig)
                        {
                            let _ = self.dir.send_alias_reply_with_seq(
                                from,
                                alias_ref,
                                payload,
                                priority_send,
                                seq_token,
                            );
                        }
                    }
                } else {
                    let _ = self.dir.send_alias_reply_with_seq(
                        from_pid,
                        alias_ref,
                        payload,
                        priority,
                        Some(seq_token),
                    );
                }
            }
            KernelTurnEvent::TraceDeliver {
                tracer,
                payload,
                has_scheduler_id,
            } => {
                if dreamvm_core_actor::trace_registry::is_module_tracer(tracer) {
                    crate::tracer_module::deliver(
                        &self.dir,
                        &self.code_server,
                        &self.atoms,
                        tracer,
                        from_pid,
                        &payload,
                        has_scheduler_id,
                    );
                } else if tracer.as_port().is_some() {
                    write_trace_to_port(
                        &self.dir,
                        &self.code_server,
                        &self.atoms,
                        tracer,
                        from_pid,
                        &payload,
                    );
                } else {
                    self.route_signal(
                        tracer,
                        SignalEnvelope::Message {
                            from: from_pid,
                            payload,
                        },
                    );
                }
            }
            KernelTurnEvent::SetTrace {
                target,
                session,
                how,
                mask,
                explicit_tracer,
                acknowledge,
            } => {
                let routed = self.route_signal(
                    target,
                    SignalEnvelope::SetTrace {
                        caller: from_pid,
                        session,
                        how,
                        mask,
                        explicit_tracer,
                        acknowledge,
                    },
                );
                // A target gone since the call checked it has nothing left to change.
                if !routed && acknowledge {
                    let _ = self.dir.send_signal(from_pid, SignalEnvelope::TraceChanged);
                }
            }
            KernelTurnEvent::Link { target } => {
                self.record_flight_event(
                    sender_gates.0,
                    from_pid,
                    sender_gates.1,
                    dreamvm_core_actor::DescheduleReason::None,
                    FlightKind::Link,
                    0,
                    target.0,
                );
                if !self.route_signal(target, SignalEnvelope::Link { from: from_pid }) {
                    // A link signal that finds no process triggers a `noproc` exit signal from
                    // that process, queued behind the signals it sent the caller before exiting.
                    // `erts_proc_sig_send_link_exit`: a linked exit, so the fold drops the
                    // link and honours its `priority` flag.
                    let _ = self.dir.send_signal(
                        from_pid,
                        SignalEnvelope::Exit {
                            from: target,
                            reason: DetachedTerm::immediate(RawWord::atom(self.dir.atom_noproc)),
                            linked: true,
                            direct_kill: false,
                            seq_token: None,
                        },
                    );
                }
            }
            KernelTurnEvent::Unlink { target } => {
                let _ = self.route_signal(
                    target,
                    SignalEnvelope::Unlink {
                        from: from_pid,
                        unlink_id: 0,
                    },
                );
            }
            KernelTurnEvent::Monitor {
                target,
                monitor_ref,
                named_target_atom,
            } => {
                if !self.route_signal(
                    target,
                    SignalEnvelope::Monitor {
                        observer: from_pid,
                        monitor_ref,
                        named_target_atom,
                    },
                ) {
                    // A monitor signal that finds no process is answered by a `noproc` down
                    // signal from that process, so it queues behind every signal the target
                    // sent the caller before exiting (OTP `ref_man_processes`, "Signals").
                    let _ = self.dir.send_signal(
                        from_pid,
                        SignalEnvelope::Down {
                            monitor_ref,
                            dead_pid: target,
                            named_target_atom,
                            reason: DetachedTerm::immediate(RawWord::atom(self.dir.atom_noproc)),
                        },
                    );
                }
            }
            KernelTurnEvent::Demonitor {
                target,
                monitor_ref,
            } => self.route_demonitor(from_pid, target, monitor_ref),
            KernelTurnEvent::StartProcess { sched_id, spawn } => {
                self.dir.shards[sched_id as usize].enqueue_spawn(*spawn);
                if sched_id == self.sched_id {
                    // Ahead of the processes this turn's later signals wake.
                    self.drain_pending_spawns();
                }
            }
            KernelTurnEvent::Exit {
                target,
                reason,
                direct_kill,
            } => {
                let _ = self.route_signal(
                    target,
                    SignalEnvelope::Exit {
                        from: from_pid,
                        reason,
                        linked: false,
                        direct_kill,
                        seq_token: None,
                    },
                );
            }
            KernelTurnEvent::AliasExit {
                alias_ref,
                reason,
                priority,
            } => {
                let _ = self
                    .dir
                    .send_alias_exit(from_pid, None, alias_ref, reason, priority);
            }
            KernelTurnEvent::TargetRequest {
                target,
                signal,
                dead_reply,
            } => {
                let starts_suspend = matches!(
                    signal,
                    SignalEnvelope::Suspend(SuspendSignal::Monitor { .. })
                );
                let asks_process_info = matches!(signal, SignalEnvelope::ProcessInfoRequest { .. });
                let gc_dead_reply = match &signal {
                    SignalEnvelope::GarbageCollect {
                        requester,
                        reply_false,
                        ..
                    } => Some((*requester, reply_false.clone())),
                    _ => None,
                };
                if !self.route_signal(target, signal) {
                    if let Some((requester, reply_false)) = gc_dead_reply {
                        let _ = self.dir.send_signal(
                            requester,
                            SignalEnvelope::Message {
                                from: target,
                                payload: reply_false,
                            },
                        );
                    }
                    if asks_process_info {
                        // `process_info` on a process that is gone answers `undefined`.
                        let _ = self.dir.send_signal(
                            from_pid,
                            SignalEnvelope::ProcessInfoReply {
                                result: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEFINED)),
                            },
                        );
                    }
                    if let Some(Some(sender)) = self.slots.get_mut(sender_slot as usize) {
                        if starts_suspend && let Some(cold) = sender.exec.cold_suspended.as_mut() {
                            cold.suspendees.retain(|&(p, _)| p != target);
                        }
                        if let Some((tag, reply)) = dead_reply {
                            send_tagged_reply(
                                sender,
                                &self.dir,
                                from_pid,
                                tag,
                                RawWord::atom(reply),
                            );
                        }
                    }
                }
            }
            KernelTurnEvent::PortExit {
                target,
                port,
                reason,
            } => {
                let _ = self.route_signal(
                    target,
                    SignalEnvelope::Exit {
                        from: port,
                        reason,
                        linked: false,
                        direct_kill: false,
                        seq_token: None,
                    },
                );
            }
        }
    }

    /// Fast path for folding a signal directly into a local actor owned by this
    /// scheduler shard (`0` `RwLock`, `0` inbox `Mutex`, `0` `dirty_slots` lock,
    /// `0` `SchedulerDoorbell`). Returns `Some(sig)` to fall back whenever the
    /// slot has pending cross-shard signals, active tracing/monitoring, or
    /// special system-task envelopes handled by `drain_signals_for_slot`.
    fn try_direct_local_fold(
        &mut self,
        slot_idx: u32,
        expected_pid: Option<RawWord>,
        sig: SignalEnvelope,
    ) -> Option<SignalEnvelope> {
        let fast_sig = matches!(
            sig,
            SignalEnvelope::Message { .. }
                | SignalEnvelope::TracedMessage { .. }
                | SignalEnvelope::CausalMessage { .. }
                | SignalEnvelope::InitCausalToken { .. }
                | SignalEnvelope::AliasReply { .. }
                | SignalEnvelope::CausalAliasReply { .. }
                | SignalEnvelope::Link { .. }
                | SignalEnvelope::Unlink { .. }
                | SignalEnvelope::Monitor { .. }
                | SignalEnvelope::Demonitor { .. }
                | SignalEnvelope::Down { .. }
                | SignalEnvelope::Exit {
                    direct_kill: false,
                    ..
                }
                | SignalEnvelope::AliasExit { .. }
                | SignalEnvelope::WakeActivation { .. }
        );
        if !fast_sig
            || (self.dir.monitor_flags.get()
                & dreamvm_core_actor::trace_registry::MONITOR_TURN_MASK)
                != 0
        {
            return Some(sig);
        }
        if self.in_progress_slot == Some(slot_idx) {
            return Some(sig);
        }
        let idx = slot_idx as usize;
        let unavailable = self
            .slot_arcs
            .get(idx)
            .and_then(Option::as_ref)
            .is_none_or(|ps| {
                ps.has_pending_signals()
                    || ps.is_killed()
                    || ps.live_generation().is_none()
                    || ps.route() != (self.sched_id, slot_idx)
            });
        if unavailable {
            return Some(sig);
        }
        let Some(Some(actor)) = self.slots.get_mut(idx) else {
            return Some(sig);
        };
        if let Some(pid) = expected_pid
            && actor.hot.pid != pid
        {
            return Some(sig);
        }
        if (actor.hot.gates & (gate_bits::TRACE_SEND_RECV | gate_bits::TRACE_PROCS)) != 0 {
            return Some(sig);
        }
        let was_dirty_waiter = actor
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.parked_on_dirty_nif);
        let folded = fold_signal_into_actor(actor, sig, &self.dir, &mut self.timer_wheel);
        if was_dirty_waiter
            && !actor
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.parked_on_dirty_nif)
        {
            self.dir.shards[self.sched_id as usize].dec_dirty_waiters();
        }
        match folded {
            SignalFoldResult::KeepRunning { woke } => {
                let qlen = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u32;
                if let Some(Some(ps)) = self.slot_arcs.get(idx) {
                    publish_monitors(ps, actor);
                    if !woke && ps.msg_queue_len.load(Ordering::Relaxed) != qlen {
                        ps.msg_queue_len.store(qlen, Ordering::Release);
                    }
                }
                if woke {
                    self.finish_wake_slot(slot_idx, 0, Some(qlen));
                }
            }
            SignalFoldResult::Terminate { reason } => {
                self.terminate_actor(slot_idx, false, None, None, reason);
            }
        }
        None
    }

    /// Delivers an alias reply straight into an idle same-scheduler receiver. The
    /// monitor the alias carried ends with a `Demonitor` signal, so it keeps its
    /// place behind the target's queued signals. Returns whether the reply was
    /// handled.
    fn try_direct_local_alias_reply(
        &mut self,
        slot_idx: u32,
        alias_ref: u64,
        payload_opt: &mut Option<DetachedTerm>,
        priority_send: bool,
        seq_token_opt: &mut Option<dreamvm_core_actor::DetachedSeqTraceToken>,
    ) -> bool {
        if (self.dir.monitor_flags.get() & dreamvm_core_actor::trace_registry::MONITOR_TURN_MASK)
            != 0
            || self.in_progress_slot == Some(slot_idx)
            || dreamvm_core_heap::quota::has_active_isolate_quota()
        {
            return false;
        }
        let idx = slot_idx as usize;
        let unavailable = self
            .slot_arcs
            .get(idx)
            .and_then(Option::as_ref)
            .is_none_or(|ps| {
                ps.has_pending_signals()
                    || ps.is_killed()
                    || ps
                        .live_generation()
                        .is_none_or(|g| !dreamvm_core_actor::alias_matches_generation(alias_ref, g))
                    || ps.route() != (self.sched_id, slot_idx)
            });
        if unavailable {
            return false;
        }
        let (client_pid, auto_demon_target, woke, qlen, clear_prio_flag) = {
            let Some(Some(actor)) = self.slots.get_mut(idx) else {
                return false;
            };
            if matches!(
                actor.hot.status,
                ActorStatus::Completed | ActorStatus::Faulted
            ) {
                *payload_opt = None;
                return true;
            }
            if (actor.hot.gates & (gate_bits::TRACE_SEND_RECV | gate_bits::TRACE_PROCS)) != 0
                || actor.has_active_call_waits()
            {
                return false;
            }
            let (accepted, auto_demon_target) = actor.consume_or_check_alias(alias_ref);
            if !accepted {
                *payload_opt = None;
                return true;
            }
            let Some(payload) = payload_opt.take() else {
                return true;
            };
            let seq_token = seq_token_opt.take();
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            if priority_send && (alias_ref & ALIAS_PRIORITY_FLAG) != 0 {
                actor.exec.mailbox.push_priority_with_seq(
                    actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    msg_word,
                    seq_token,
                );
            } else {
                actor.exec.mailbox.push_back_with_seq(msg_word, seq_token);
            }
            let woke = actor.wake_on_message(&mut self.timer_wheel);
            let qlen = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u32;
            let clear_prio_flag =
                (alias_ref & ALIAS_PRIORITY_FLAG) != 0 && !actor.priority_messages();
            if auto_demon_target.is_some()
                && let Some(Some(ps)) = self.slot_arcs.get(idx)
            {
                publish_monitors(ps, actor);
            }
            (
                actor.hot.pid,
                auto_demon_target,
                woke,
                qlen,
                clear_prio_flag,
            )
        };

        let clear_bits =
            u32::from(clear_prio_flag) * dreamvm_core_actor::PROC_FLAG_PRIORITY_MESSAGES;
        if woke {
            self.finish_wake_slot(slot_idx, clear_bits, Some(qlen));
        } else if let Some(Some(ps)) = self.slot_arcs.get(idx) {
            if ps.msg_queue_len.load(Ordering::Relaxed) != qlen {
                ps.msg_queue_len.store(qlen, Ordering::Release);
            }
            if clear_bits != 0 {
                ps.proc_flags_bits.fetch_and(!clear_bits, Ordering::Release);
            }
        }

        if let Some(target) = auto_demon_target {
            self.route_demonitor(client_pid, target, alias_ref);
        }

        true
    }

    /// [`PidSlotDirectory::demonitor`], folding the signal now when the target is here.
    fn route_demonitor(&mut self, observer: RawWord, target: RawWord, monitor_ref: u64) {
        if target.as_pid().is_some() {
            let signal = SignalEnvelope::Demonitor {
                observer,
                monitor_ref,
            };
            let _ = self.route_signal(target, signal);
        } else {
            self.dir.demonitor(observer, target, monitor_ref);
        }
    }

    /// Queues a process that just became runnable, publishing that it stopped
    /// waiting. `extra_clear_bits` are further `PROC_FLAG_*` bits to clear, and
    /// `qlen` the new message queue length when it changed.
    ///
    /// The caller has just moved the process into `Runnable`, and its slot is not
    /// in the run queue: one wake edge queues it exactly once.
    fn finish_wake_slot(&mut self, slot_idx: u32, extra_clear_bits: u32, qlen: Option<u32>) {
        debug_assert!(
            self.slots
                .get(slot_idx as usize)
                .and_then(Option::as_ref)
                .is_some_and(|actor| actor.hot.status == ActorStatus::Runnable),
            "woke a process that is not runnable"
        );
        if let Some(Some(ps)) = self.slot_arcs.get(slot_idx as usize) {
            if let Some(qlen) = qlen
                && ps.msg_queue_len.load(Ordering::Relaxed) != qlen
            {
                ps.msg_queue_len.store(qlen, Ordering::Release);
            }
            ps.proc_flags_bits.fetch_and(
                !(dreamvm_core_actor::PROC_FLAG_WAITING | extra_clear_bits),
                Ordering::Release,
            );
        }
        let wake_ns = self.sample_now_ns();
        self.transition_slot_wait(
            slot_idx,
            dreamvm_core_actor::WaitBucket::RunQueueWait,
            wake_ns,
        );
        self.run_queue.push_back(slot_idx);
        if self.profile.is_some() {
            self.emit_profile_proc(slot_idx, true);
        }
    }

    fn route_signal(&mut self, target_pid: RawWord, sig: SignalEnvelope) -> bool {
        if let Some((sched, _, slot_idx)) = target_pid.as_pid()
            && sched == self.sched_id
        {
            match self.try_direct_local_fold(slot_idx, Some(target_pid), sig) {
                None => return true,
                Some(sig) => return self.dir.send_signal(target_pid, sig),
            }
        }
        self.dir.send_signal(target_pid, sig)
    }

    /// Parks the process at `slot_idx` until the code coordinator answers its autoload,
    /// load, or `on_load` wait, which only [`Actor::wake_from_park`] ends
    /// (`parked_on_code_op`). The caller then adds it to that wait's waiters. A parked
    /// process does not run again until woken, which takes it off its list, so it
    /// waits on one list at most once.
    fn park_on_code_op(&mut self, slot_idx: u32) {
        debug_assert!(
            ![
                &self.autoload_waiters,
                &self.load_binary_waiters,
                &self.on_load_waiters,
            ]
            .iter()
            .any(|waiters| waiters.iter().any(|&(_, s)| s == slot_idx)),
            "a process waiting on the code coordinator parked again"
        );
        if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
            actor.hot.status = ActorStatus::WaitingRecv;
            actor.cold_mut().parked_on_code_op = true;
        }
        if let Some(Some(actor)) = self.slots.get(slot_idx as usize) {
            self.sync_pid_slot_telemetry(actor, slot_idx);
        }
    }

    pub fn wake_on_load_waiters(&mut self, mod_atom: u32) {
        let mut idx = 0usize;
        while idx < self.on_load_waiters.len() {
            if self.on_load_waiters[idx].0 == mod_atom {
                let (_, slot_idx) = self.on_load_waiters.swap_remove(idx);
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                    && actor.wake_from_park()
                {
                    self.finish_wake_slot(slot_idx, 0, None);
                }
            } else {
                idx += 1;
            }
        }
        let mut ready_spawns = Vec::new();
        let mut s_idx = 0usize;
        while s_idx < self.deferred_spawns.len() {
            if self.deferred_spawns[s_idx].0 == mod_atom {
                ready_spawns.push(self.deferred_spawns.swap_remove(s_idx).1);
            } else {
                s_idx += 1;
            }
        }
        for req in ready_spawns {
            self.instantiate_spawn(req);
        }
    }

    pub fn wake_load_binary_waiters(&mut self, mod_atom: u32, move_to_on_load: bool) {
        let mut idx = 0usize;
        while idx < self.load_binary_waiters.len() {
            if self.load_binary_waiters[idx].0 == mod_atom {
                let (_, slot_idx) = self.load_binary_waiters.swap_remove(idx);
                if move_to_on_load {
                    self.on_load_waiters.push((mod_atom, slot_idx));
                } else if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                    && actor.wake_from_park()
                {
                    self.finish_wake_slot(slot_idx, 0, None);
                }
            } else {
                idx += 1;
            }
        }
    }

    pub fn wake_autoload_waiters(&mut self, mod_atom: u32, move_to_on_load: bool) {
        let mut idx = 0usize;
        while idx < self.autoload_waiters.len() {
            if self.autoload_waiters[idx].0 == mod_atom {
                let (_, slot_idx) = self.autoload_waiters.swap_remove(idx);
                if move_to_on_load {
                    self.on_load_waiters.push((mod_atom, slot_idx));
                } else if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                    && actor.wake_from_park()
                {
                    self.finish_wake_slot(slot_idx, 0, None);
                }
            } else {
                idx += 1;
            }
        }
        if !move_to_on_load {
            let mut ready_spawns = Vec::new();
            let mut s_idx = 0usize;
            while s_idx < self.deferred_spawns.len() {
                if self.deferred_spawns[s_idx].0 == mod_atom {
                    ready_spawns.push(self.deferred_spawns.swap_remove(s_idx).1);
                } else {
                    s_idx += 1;
                }
            }
            for req in ready_spawns {
                self.instantiate_spawn(req);
            }
        }
    }

    /// Logs OTP's `Error in process ... with exit value` report for a process
    /// dying of an uncaught exception with `exit_value`.
    fn report_uncaught_exception(&mut self, slot_idx: u32, exit_value: &DetachedTerm) {
        let Some(Some(actor)) = self.slots.get(slot_idx as usize) else {
            return;
        };
        let pid = actor.hot.pid;
        // A host that observes the exit, such as `Node::eval`'s runner, receives
        // the exception itself; for it the exception is caught, not uncaught.
        if self
            .results
            .as_ref()
            .is_some_and(|r| r.lock().unwrap_or_else(|e| e.into_inner()).is_watched(pid))
        {
            return;
        }
        let Some(group_leader) = self.detached_group_leader(slot_idx) else {
            return;
        };
        let payload = crate::emulator_log::uncaught_exception_report(
            pid,
            exit_value,
            self.alive_node_name(),
            &group_leader,
            &self.atoms,
        );
        self.send_emulator_report(pid, payload);
    }

    /// Sends an emulator report from `from` to the system logger. The target is
    /// resolved only for a report that is sent, since resolving replaces an
    /// exited logger with `logger`; a configured process that exits before the
    /// report reaches it is replaced the same way and the report goes on to
    /// `logger` (OTP's system message dispatcher, erl_trace.c).
    fn send_emulator_report(&mut self, from: RawWord, payload: DetachedTerm) {
        let logger_atom = self.atoms.intern("logger");
        for _ in 0..2 {
            let Some(logger) = crate::emulator_log::system_logger_target(
                &self.code_server,
                &self.dir,
                logger_atom,
                Some(from),
            ) else {
                return;
            };
            let report = SignalEnvelope::Message {
                from,
                payload: payload.clone(),
            };
            if self.route_signal(logger, report) {
                return;
            }
        }
    }

    /// Sends the literal-area collector one `copy_literals` message for each literal
    /// area retired since the last call (`erts_queue_release_literals`). Retirements
    /// wait until the collector has started, and any notices refused by signal routing
    /// are retained on the directory so a subsequent pass retries them.
    fn notify_literal_area_collector(&mut self, from: RawWord) {
        let Some(&collector) = self.code_server.literal_area_collector.get() else {
            return;
        };
        let owed = self
            .code_server
            .literal_pool()
            .take_notifications()
            .saturating_add(self.dir.take_pending_literal_collector_notices());
        if owed == 0 {
            return;
        }
        let msg = RawWord::atom(self.atoms.intern("copy_literals"));
        let mut undelivered = 0usize;
        for i in 0..owed {
            if !self.route_signal(
                collector,
                SignalEnvelope::Message {
                    from,
                    payload: DetachedTerm::immediate(msg),
                },
            ) {
                undelivered = owed - i;
                break;
            }
        }
        if undelivered > 0 {
            self.dir
                .restore_pending_literal_collector_notices(undelivered);
        }
    }

    /// The group leader of the process in `slot_idx` for an emulator report, copied out
    /// of its heap: a remote group leader is a boxed pid on that heap, which a report
    /// built on its own scratch heap cannot point at. `None` when it names no term.
    fn detached_group_leader(&mut self, slot_idx: u32) -> Option<DetachedTerm> {
        let actor = self.slots.get_mut(slot_idx as usize)?.as_mut()?;
        let word = effective_group_leader(
            actor.exec.group_leader(),
            &self.dir,
            Some(&self.atoms),
            actor.hot.pid,
        );
        DetachedTerm::try_from_owner(&mut actor.exec.heap, word).ok()
    }

    /// The node name an emulator report names, when distribution is alive.
    fn alive_node_name(&self) -> Option<RawWord> {
        self.dir
            .subsystems()
            .is_some_and(|s| s.dist_is_alive())
            .then(|| RawWord::atom(self.dir.local_node_atom()))
    }

    /// Logs OTP's `maximum heap size reached` report for a process its
    /// `max_heap_size` kills, when the setting's `error_logger` asks for it.
    fn report_max_heap_size_reached(&mut self, slot_idx: u32) {
        let Some(Some(actor)) = self.slots.get(slot_idx as usize) else {
            return;
        };
        let cold = actor.exec.cold_suspended.as_deref();
        let Some(setting) = cold.map(|c| c.max_heap).filter(|m| m.error_logger) else {
            return;
        };
        let Some(group_leader) = self.detached_group_leader(slot_idx) else {
            return;
        };
        let Some(Some(actor)) = self.slots.get(slot_idx as usize) else {
            return;
        };
        let from = actor.hot.pid;
        let payload = crate::emulator_log::max_heap_size_report(
            actor,
            setting,
            self.alive_node_name(),
            &group_leader,
            &self.atoms,
        );
        self.send_emulator_report(from, payload);
    }

    /// Sends `{trace, Pid, out, Where}` when the process leaves the scheduler alive.
    fn trace_sched_out(&self, slot_idx: u32, pid: RawWord) {
        let Some(Some(actor)) = self.slots.get(slot_idx as usize) else {
            return;
        };
        if (actor.hot.gates & gate_bits::TRACE_RUNNING) == 0 {
            return;
        }
        for (tracer, payload, has_sched) in sched_traces(
            actor,
            &self.code_server,
            &self.atoms,
            "out",
            dreamvm_core_actor::actor_trace_flags::TF_SCHED_MASK,
            false,
        ) {
            send_trace_with_sched(
                &self.dir,
                &self.code_server,
                &self.atoms,
                tracer,
                pid,
                payload,
                Some(has_sched),
            );
        }
    }

    /// Ends a process. `scheduled` says whether it is running a turn; one that
    /// is not is scheduled in to exit, as OTP runs the exit on the process.
    fn terminate_actor(
        &mut self,
        slot_idx: u32,
        scheduled: bool,
        normal_return: Option<DetachedTerm>,
        uncaught_exception: Option<(u32, DetachedTerm)>,
        reason: DetachedTerm,
    ) {
        self.terminate_actor_answering(
            slot_idx,
            scheduled,
            normal_return,
            uncaught_exception,
            reason,
            Vec::new_in(OriginAlloc::new()),
        );
    }

    /// [`Self::terminate_actor`] for a process whose `unfolded` signals, taken from its
    /// inbox before it ended, were never folded. They are older than anything queued
    /// since, and are answered ahead of it as one history.
    fn terminate_actor_answering(
        &mut self,
        slot_idx: u32,
        scheduled: bool,
        normal_return: Option<DetachedTerm>,
        uncaught_exception: Option<(u32, DetachedTerm)>,
        reason: DetachedTerm,
        mut unfolded: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    ) {
        let Some(mut actor) = self.slots.get_mut(slot_idx as usize).and_then(|s| s.take()) else {
            return;
        };
        if let Some(cold) = actor.exec.cold_suspended.as_mut()
            && core::mem::take(&mut cold.parked_on_dirty_nif)
        {
            self.dir.shards[self.sched_id as usize].dec_dirty_waiters();
        }
        if let Some(op) = actor
            .exec
            .cold_suspended
            .as_deref()
            .and_then(|cold| cold.pending_code_op)
        {
            self.code_server
                .discard_code_op_outcome(op.receipt_key(actor.hot.pid.0));
        }
        // A traced process's tracers stop counting for `trace/3`'s one-tracer rule.
        if actor
            .exec
            .cold_suspended
            .as_deref()
            .is_some_and(|c| c.tracer_pid.is_some() || !c.session_tracers.is_empty())
        {
            let pid = actor.hot.pid;
            self.dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracees
                .retain(|t| t.tracee != pid);
        }
        let sched_traced = (actor.hot.gates & gate_bits::TRACE_RUNNING) != 0;
        if sched_traced && !scheduled {
            for (tracer, payload, has_sched) in sched_traces(
                &actor,
                &self.code_server,
                &self.atoms,
                "in",
                dreamvm_core_actor::actor_trace_flags::TF_SCHED_MASK,
                false,
            ) {
                send_trace_with_sched(
                    &self.dir,
                    &self.code_server,
                    &self.atoms,
                    tracer,
                    actor.hot.pid,
                    payload,
                    Some(has_sched),
                );
            }
        }
        flush_receive_traces(&mut actor, &self.dir, &self.code_server, &self.atoms);
        self.terminated_count = self.terminated_count.wrapping_add(1);
        self.dir.shards[self.sched_id as usize].note_exit_started();
        self.unregister_active_slot(slot_idx);
        self.dir.release_multi_scheduling_blocks(actor.hot.pid);
        self.dir.release_scheduler_wall_time(actor.hot.pid);
        self.on_load_waiters.retain(|&(_, s)| s != slot_idx);
        self.autoload_waiters.retain(|&(_, s)| s != slot_idx);
        self.load_binary_waiters.retain(|&(_, s)| s != slot_idx);
        self.run_queue.retain(|&s| s != slot_idx);
        self.offline_bound.retain(|&s| s != slot_idx);
        if actor.hot.active_timer.is_some() {
            let _ = self.timer_wheel.cancel(actor.hot.active_timer);
            actor.hot.active_timer = TimerToken::NONE;
        }
        let exit_ns = self.sample_now_ns();
        self.record_flight_event(
            actor.hot.gates,
            actor.hot.pid,
            actor.hot.home_tag as u8,
            dreamvm_core_actor::DescheduleReason::Exited,
            FlightKind::Exit,
            0,
            reason.as_atom().unwrap_or(0) as u64,
        );
        self.transition_slot_wait(slot_idx, dreamvm_core_actor::WaitBucket::Exited, exit_ns);

        // Freeze a post-mortem `IncidentRecord` on an abnormal exit.
        if !is_normal_like_exit(&reason, &self.atoms) {
            if let Some(reg_atom) = self.dir.registered_name_of(actor.hot.pid) {
                let _ = self.dir.record_abnormal_crash(
                    dreamvm_core_actor::RecentCrashKey::RegisteredName(reg_atom),
                    exit_ns,
                );
            }
            if let Some(ps) = self.dir.slot_for_pid(actor.hot.pid)
                && let Some((m, f, a)) = ps.initial_call()
                && m != 0
                && !(m == dreamvm_core_word::ATOM_ERLANG && self.atoms.eq_str(f, "apply"))
            {
                let _ = self.dir.record_abnormal_crash(
                    dreamvm_core_actor::RecentCrashKey::InitialMfa(m, f, a),
                    exit_ns,
                );
            }

            let mut merged = Vec::new();
            let mut window_exhausted = false;
            let mut min_first_ts = u64::MAX;
            let mut max_last_ts = 0u64;
            for ring in self
                .dir
                .shard_flight_rings
                .iter()
                .take(self.dir.online_schedulers())
            {
                let (written, f_ts, l_ts) = ring.coverage_bounds();
                if written > (ring.capacity() as u64).min(512) {
                    window_exhausted = true;
                }
                if f_ts != 0 {
                    min_first_ts = min_first_ts.min(f_ts);
                }
                max_last_ts = max_last_ts.max(l_ts);
                merged.extend(ring.snapshot_tail(512));
            }
            merged.sort_by_key(|e| (e.seq, e.sched_id));
            let earliest_seq = merged.first().map_or(0, |e| e.seq);
            let window_ns = if min_first_ts != u64::MAX {
                exit_ns.max(max_last_ts).saturating_sub(min_first_ts)
            } else {
                0
            };
            let snap = FlightRing::extract_incident_with_window(
                merged,
                actor.hot.pid,
                window_exhausted,
                window_ns,
                earliest_seq,
            );
            let wp = self
                .dir
                .slot_for_pid(actor.hot.pid)
                .map(|s| s.wait_profile_snapshot(exit_ns))
                .unwrap_or_default();
            let is_sens = actor
                .exec
                .cold_suspended
                .as_deref()
                .is_some_and(|c| c.sensitive);
            let reason_summary = if is_sens {
                "$redacted".to_string()
            } else {
                match reason.as_atom().and_then(|a| self.atoms.resolve(a)) {
                    Some(name) => name,
                    None => reason
                        .with_read(|read, root| {
                            dreamvm_core_heap::term_printer::render_term(
                                read,
                                &self.atoms,
                                None,
                                root.raw(),
                                64,
                                Some(256),
                            )
                            .ok()
                            .map(|b| String::from_utf8_lossy(&b).into_owned())
                        })
                        .unwrap_or_else(|| format!("{reason:?}")),
                }
            };
            let inspected_state = match &actor.exec.home {
                ExecutionHome::RustService(svc) => svc.inspect_crash_summary(is_sens),
                _ => None,
            };
            let causal_token = actor
                .exec
                .cold_suspended
                .as_deref()
                .and_then(|c| c.causal_token.as_deref().copied());
            let (causal_ingress, causal_hops) = match causal_token {
                Some(tok) => match self.dir.causal_contexts.get_for_token(&tok) {
                    Some(ctx) => (Some(ctx.ingress_label), ctx.hops),
                    None => (self.atoms.resolve(tok.ingress_tag), Vec::new()),
                },
                None => (None, Vec::new()),
            };
            let state_lineage = if is_sens {
                Vec::new()
            } else {
                actor
                    .exec
                    .cold_suspended
                    .as_deref()
                    .and_then(|c| c.state_lineage.as_deref())
                    .map_or_else(
                        Vec::new,
                        dreamvm_core_actor::StateLineageRing::ordered_entries,
                    )
            };
            let mut mailbox_heads = Vec::new();
            if !is_sens {
                let mut unread_words = Vec::new();
                actor
                    .exec
                    .mailbox
                    .push_live_roots(actor.hot.msg_head, &mut unread_words);
                for mw in unread_words.into_iter().take(8) {
                    if let Some(rendered) = actor
                        .exec
                        .heap
                        .with_turn_read(mw, |read, _| {
                            dreamvm_core_heap::term_printer::render_term(
                                read,
                                &self.atoms,
                                None,
                                mw,
                                32,
                                Some(160),
                            )
                            .ok()
                            .map(|b| String::from_utf8_lossy(&b).into_owned())
                        })
                        .flatten()
                    {
                        mailbox_heads.push(rendered);
                    }
                }
            }

            let mut shadow_snaps: Vec<dreamvm_core_actor::ShadowFrameSnapshot> = Vec::new();
            let mut shadow_dropped: u64 = 0;
            let mut stitched_stack: Vec<String> = Vec::new();
            if let ExecutionHome::Beam(ref beam) = actor.exec.home {
                let cur_mod = self
                    .code_server
                    .get_by_id(beam.active_mod_id)
                    .unwrap_or(&beam.module);
                if let Some(f) = cur_mod.function_containing_pc(actor.hot.pc) {
                    let loc_s = crate::beam_ops::frame_location(
                        Some(&self.atoms),
                        cur_mod,
                        actor.hot.pc,
                        f.func_info_pc,
                    )
                    .map_or_else(String::new, |(fl, ln)| format!(" ({fl}:{ln})"));
                    stitched_stack.push(format!(
                        "{}:{}/{}{}",
                        self.atoms.resolve(cur_mod.name_atom).unwrap_or_default(),
                        self.atoms.resolve(f.fun_atom).unwrap_or_default(),
                        f.arity,
                        loc_s
                    ));
                }
                if let Some(ring) = actor
                    .exec
                    .cold_suspended
                    .as_deref()
                    .and_then(|c| c.shadow_ring.as_deref())
                {
                    let (head, dropped, tail) = ring.ordered_frames();
                    shadow_dropped = dropped;
                    for sf in tail.into_iter().rev().chain(head.into_iter().rev()) {
                        let m_s = self.atoms.resolve(sf.module_atom).unwrap_or_default();
                        let f_s = self.atoms.resolve(sf.fun_atom).unwrap_or_default();
                        let loc = self
                            .code_server
                            .get_by_id(u32::from(sf.mod_id_low16))
                            .filter(|m| m.name_atom == sf.module_atom)
                            .or_else(|| self.code_server.get_active(sf.module_atom).map(|a| &**a))
                            .and_then(|m| {
                                let fd = m.function_containing_pc(sf.insn_pc)?;
                                crate::beam_ops::frame_location(
                                    Some(&self.atoms),
                                    m,
                                    sf.insn_pc,
                                    fd.func_info_pc,
                                )
                            });
                        let mfa_str = format!("{m_s}:{f_s}/{}", sf.arity);
                        if sf.repeat > 1 {
                            stitched_stack.push(format!("[elided: {mfa_str} x{}]", sf.repeat));
                        } else {
                            stitched_stack.push(format!("[elided: {mfa_str}]"));
                        }
                        shadow_snaps.push(dreamvm_core_actor::ShadowFrameSnapshot {
                            mfa: mfa_str,
                            file: loc.as_ref().map(|(fl, _)| fl.clone()),
                            line: loc.map_or(0, |(_, ln)| ln),
                            repeats: sf.repeat,
                        });
                    }
                }
                for cf in beam.call_frames.iter().rev().take(16) {
                    if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                        let cpc = cf.ret_pc.saturating_sub(1);
                        if let Some(cm) = self.code_server.get_by_id(cf.caller_mod_id)
                            && let Some(fd) = cm.function_containing_pc(cpc)
                        {
                            stitched_stack.push(format!(
                                "{}:{}/{}",
                                self.atoms.resolve(cm.name_atom).unwrap_or_default(),
                                self.atoms.resolve(fd.fun_atom).unwrap_or_default(),
                                fd.arity,
                            ));
                        }
                    }
                }
            }
            if let Some(cold) = actor.exec.cold_suspended.as_deref() {
                for bm in cold.project_boundary_markers().into_iter().rev() {
                    stitched_stack.push(format!(
                        "{{dreamvm_boundary, {}, {}:{}/{}}}",
                        bm.kind.as_str(),
                        self.atoms.resolve(bm.mod_atom).unwrap_or_default(),
                        self.atoms.resolve(bm.fun_atom).unwrap_or_default(),
                        bm.arity,
                    ));
                }
            }
            let fp = crash_fingerprint(
                crash_reason_class(&reason_summary, reason.as_atom().is_some()),
                stitched_stack
                    .iter()
                    .filter(|s| !s.starts_with("[elided:"))
                    .map(|s| s.split(" (").next().unwrap_or(s)),
            );

            let _ = self.dir.incidents.record_incident_full(
                exit_ns,
                actor.hot.pid,
                self.sched_id,
                reason_summary,
                fp,
                snap,
                wp,
                None,
                inspected_state,
                stitched_stack,
                shadow_snaps,
                shadow_dropped,
                dreamvm_core_actor::IncidentProvenanceExtras {
                    causal_token,
                    causal_ingress,
                    causal_hops,
                    state_lineage,
                    mailbox_heads,
                },
            );
        }
        // Retire all active `call_waits`, native sleep timers, and parked/active `ThreadBridge`s
        // on this owning scheduler OS thread before tearing down the process.
        dreamvm_core_actor::cancel_all_call_waits(&mut actor, &self.dir, &mut self.timer_wheel);
        match &mut actor.exec.home {
            ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(&mut self.timer_wheel),
            ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(&mut self.timer_wheel),
            ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
            _ => {}
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref_mut() {
            for act in &mut cold.caller_frames {
                if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                    match &mut n.native {
                        ExecutionHome::RustFuture(fh) => {
                            fh.cancel_sleep_timer(&mut self.timer_wheel);
                        }
                        ExecutionHome::RustFiber(fib) => {
                            fib.cancel_sleep_timer(&mut self.timer_wheel);
                        }
                        ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                        _ => {}
                    }
                }
            }
        }
        let pid = actor.hot.pid;
        // Retire the controller's marker while the exiting process still owns the name.
        if self
            .dir
            .registered_name_of(pid)
            .is_some_and(|name| self.atoms.eq_str(name, "application_controller"))
        {
            self.code_server
                .real_application_controller
                .store(false, Ordering::Release);
        }
        // The name is free before linked processes see the exit.
        self.dir.unregister_pid(pid);
        if self.dir.monitor_flags.get() & dreamvm_core_actor::trace_registry::MONITOR_RECEIVER != 0
        {
            crate::system_trace::forget_exiting_monitor(&self.dir, pid);
        }
        let total_reds = actor.hot.total_reds;
        dreamvm_core_actor::release_suspend_on_exit(&mut actor, &self.dir);
        let links = core::mem::replace(&mut actor.exec.links, Vec::new_in(OriginAlloc::new()));
        let monitors =
            core::mem::replace(&mut actor.exec.monitors, Vec::new_in(OriginAlloc::new()));
        let outbound_monitors = actor.exec.cold_suspended.as_mut().map(|cold| {
            core::mem::replace(&mut cold.outbound_monitors, Vec::new_in(OriginAlloc::new()))
        });

        if (actor.hot.gates & gate_bits::TRACE_PROCS) != 0
            && let Some(cold) = actor.exec.cold_suspended.as_ref()
        {
            let tracers: Vec<_> = dreamvm_core_actor::tracers_with(
                cold,
                dreamvm_core_actor::actor_trace_flags::TF_PROCS,
            )
            .filter(|&(_, _, tr)| tr != pid)
            .collect();
            for (_, tflags, tracer) in tracers {
                let exit_ev = crate::trace_ops::build_exit_trace_detached(
                    &mut actor.exec.heap,
                    &self.atoms,
                    pid,
                    tflags,
                    &reason,
                );
                send_trace(
                    &self.dir,
                    &self.code_server,
                    &self.atoms,
                    tracer,
                    pid,
                    exit_ev,
                );
            }
        }

        // Ports close first: OTP handles links, which close linked ports, before monitors, so
        // no `DOWN` is observable while a port the process owned is still open.
        let port_notices = self
            .dir
            .subsystems()
            .map(|subs| subs.on_exit_close_ports(pid, &reason))
            .unwrap_or_default();

        // Propagate linked exits & `DOWN` signals BEFORE releasing `live_actors` so quiescence
        // observers never see `live_actors == 0` while downstream exit/down signals are in flight!
        // Liveness ends first, so whoever receives them finds this process dead.
        // The token a dying process still holds rides its link exits, to this node's
        // trapping processes and to other nodes.
        let held = actor.exec.cold_suspended.as_deref().and_then(|cold| {
            let tok = cold.seq_token?;
            (cold.seq_reset_epoch >= self.dir.seq_reset_epoch()).then_some((
                tok,
                cold.seq_trace_clock,
                cold.seq_trace_lastcnt,
                cold.seq_reset_epoch,
            ))
        });
        let seq_token = held.map(|(tok, clock, lastcnt, reset_epoch)| {
            dreamvm_core_actor::DetachedSeqTraceToken {
                flags: tok.flags,
                label: DetachedTerm::from_owner(&mut actor.exec.heap, tok.label),
                serial: clock,
                sender: DetachedTerm::immediate(pid),
                lastcnt,
                reset_epoch,
            }
        });
        // The allocation scope of the actor's final drop: read before liveness ends, since
        // the directory stops resolving the pid to its slot then.
        let origin_slot = self
            .dir
            .slot_for_pid(pid)
            .map_or(0, |s| s.native_origin_slot());
        // Liveness ends and the process's timers go now; signals still queued for
        // it are answered once its links and monitors have heard of the exit.
        let queued = self.dir.begin_exit(pid);
        // Tables pass to their heirs and owner-tracked Rust resources run `on_owner_down`,
        // then drop `actor` (destroying its heap and any heap-held `ColdResource` handles)
        // BEFORE propagating linked `Exit` or monitor `Down` signals so an observer on
        // another scheduler waking on `DOWN` never observes the exited process's resources
        // still live.
        if let Some(subs) = self.dir.subsystems() {
            subs.on_exit_release_tables(pid);
            subs.on_exit_owner_resources(pid, &reason);
        }
        let out_exited_traces = if sched_traced {
            sched_traces(
                &actor,
                &self.code_server,
                &self.atoms,
                "out_exited",
                dreamvm_core_actor::actor_trace_flags::TF_EXITING,
                true,
            )
        } else {
            Vec::new()
        };
        crate::polyglot::drop_contained(origin_slot, actor);
        for linked_pid in links {
            let _ = self.dir.send_signal(
                linked_pid,
                SignalEnvelope::Exit {
                    from: pid,
                    reason: reason.clone(),
                    linked: true,
                    direct_kill: false,
                    seq_token: seq_token.clone().map(Box::new),
                },
            );
        }
        for mon in monitors {
            let _ = self.dir.send_signal(
                mon.observer_pid,
                SignalEnvelope::Down {
                    monitor_ref: mon.monitor_ref,
                    dead_pid: pid,
                    named_target_atom: mon.named_target_atom,
                    reason: reason.clone(),
                },
            );
        }
        if let Some(queued) = queued {
            unfolded.extend(queued);
        }
        if !unfolded.is_empty() {
            self.dir.answer_signals_after_exit(pid, unfolded);
        }
        // An exiting process removes the monitors it holds, as OTP's
        // `erts_proc_exit_handle_monitor` (`erl_monitor_link.c`) does, so targets stop
        // listing it in `monitored_by` and drop the entry.
        for OriginMonitor {
            monitor_ref,
            target,
            ..
        } in outbound_monitors.into_iter().flatten()
        {
            if target.as_pid().is_some() {
                let _ = self.dir.send_signal(
                    target,
                    SignalEnvelope::Demonitor {
                        observer: pid,
                        monitor_ref,
                    },
                );
            } else if target.as_port().is_some()
                && let Some(subs) = self.dir.subsystems()
            {
                let _ = subs.demonitor_port(target, pid, monitor_ref);
            }
        }

        // The ports' own notices follow the process's monitors (see `on_exit_close_ports`).
        if !port_notices.is_empty()
            && let Some(subs) = self.dir.subsystems()
        {
            subs.deliver_port_notices(port_notices);
        }

        // `erts_continue_exit_process` reports the finished exit last.
        for (tracer, payload, has_sched) in out_exited_traces {
            send_trace_with_sched(
                &self.dir,
                &self.code_server,
                &self.atoms,
                tracer,
                pid,
                payload,
                Some(has_sched),
            );
        }
        let record = CompletedActorRecord {
            normal_return,
            uncaught_exception,
            exit_reason: reason,
            total_reds,
        };
        self.finalize_exit(slot_idx, pid, record, seq_token.as_ref());
    }

    /// Ends an exit whose links, monitors and ports have been notified: frees the
    /// pid, stores the watched record, runs the exit hooks, and only then lets
    /// host waiters and [`PidSlotDirectory::is_idle`] see the process gone.
    fn finalize_exit(
        &mut self,
        slot_idx: u32,
        pid: RawWord,
        record: CompletedActorRecord,
        seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
    ) {
        self.dir.release_pid(pid);
        if let Some(generation) = self.guests.remove(&slot_idx) {
            self.dir.shards[self.sched_id as usize].release_guest_slot(slot_idx, generation);
        }
        let reason = record.exit_reason.clone();
        // The hooks may read the record; host waiters wait for the hooks.
        let recorded = self.publish_completed_record(pid, record, self.done_pair.is_none());
        if let Some(subs) = self.dir.subsystems() {
            let reason_atom = reason.as_atom().unwrap_or(ATOM_NORMAL);
            subs.on_actor_exit(pid, reason_atom, &reason, seq_token);
        }
        if recorded && self.done_pair.is_some() {
            self.mark_completed_waiter_ready(pid);
        }
        self.dir.shards[self.sched_id as usize].note_exit_finished();
        if recorded || self.dir.live_actors.load(Ordering::Acquire) == 0 {
            self.notify_done_waiters();
        }
    }

    fn publish_completed_record(
        &self,
        pid: RawWord,
        record: CompletedActorRecord,
        waiter_ready: bool,
    ) -> bool {
        let Some(results) = &self.results else {
            return false;
        };
        let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
        if results.is_watched(pid) {
            let rejected = results.record(pid, record, waiter_ready);
            drop(results);
            drop(rejected);
            true
        } else {
            drop(results);
            drop(record);
            false
        }
    }

    fn mark_completed_waiter_ready(&self, pid: RawWord) {
        if let Some(results) = &self.results {
            let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
            let _ = results.mark_waiter_ready(pid);
        }
    }

    fn notify_done_waiters(&self) {
        if let Some(done_pair) = &self.done_pair {
            let _g = done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            done_pair.1.notify_all();
        }
    }

    pub fn advance_timers_to(&mut self, target_ms: u64) {
        // Real time is enabled after the shard is built; from then on a timeout is
        // measured from the moment it is armed.
        if !self.timer_wheel.has_origin()
            && self.dir.is_real_time_clock()
            && let Some(origin) = self.dir.real_time_origin()
        {
            self.timer_wheel.set_origin(origin);
        }
        self.expired_timers.clear();
        self.timer_wheel
            .advance_tagged_to(target_ms, &mut self.expired_timers);
        self.dir.shards[self.sched_id as usize]
            .set_timer_wheel_deadline_hint(self.timer_wheel.next_deadline_hint_ms);
        if self.dir.debug_freezes.has_active_leases() {
            for lease in self.dir.debug_freezes.take_expired(target_ms) {
                let suspender = crate::dream_debug::lease_suspender_word(lease.lease_id);
                for frozen in lease.frozen_pids {
                    self.route_signal(
                        frozen,
                        SignalEnvelope::Suspend(dreamvm_core_actor::SuspendSignal::Demonitor {
                            suspender,
                        }),
                    );
                }
            }
        }
        let expired_batch = core::mem::take(&mut self.expired_timers);
        for ev in &expired_batch {
            let pid = ev.pid;
            let Some(slot_idx) = self.local_index(pid) else {
                continue;
            };
            match ev.kind {
                dreamvm_core_actor::TIMER_KIND_NATIVE_SLEEP => {
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid == pid
                    {
                        let mut matched_act_id = None;
                        match &mut actor.exec.home {
                            ExecutionHome::RustFuture(fh)
                                if fh.sleep_timer.is_some()
                                    && fh.sleep_timer == ev.token
                                    && fh.sleep_seq == ev.aux =>
                            {
                                fh.notify_timer_fired();
                                matched_act_id = Some(fh.activation_id);
                            }
                            ExecutionHome::RustFiber(fib)
                                if fib.sleep_timer.is_some()
                                    && fib.sleep_timer == ev.token
                                    && fib.sleep_seq == ev.aux =>
                            {
                                fib.sleep_timer = TimerToken::NONE;
                                fib.sleep_seq = 0;
                                fib.sleep_fired = true;
                                matched_act_id = Some(fib.activation_id);
                            }
                            _ => {}
                        }
                        if matched_act_id.is_none()
                            && let Some(cold) = actor.exec.cold_suspended.as_deref_mut()
                        {
                            for act in &mut cold.caller_frames {
                                if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                                    match &mut n.native {
                                        ExecutionHome::RustFuture(fh)
                                            if fh.sleep_timer.is_some()
                                                && fh.sleep_timer == ev.token
                                                && fh.sleep_seq == ev.aux =>
                                        {
                                            fh.notify_timer_fired();
                                            matched_act_id = Some(fh.activation_id);
                                            break;
                                        }
                                        ExecutionHome::RustFiber(fib)
                                            if fib.sleep_timer.is_some()
                                                && fib.sleep_timer == ev.token
                                                && fib.sleep_seq == ev.aux =>
                                        {
                                            fib.sleep_timer = TimerToken::NONE;
                                            fib.sleep_seq = 0;
                                            fib.sleep_fired = true;
                                            matched_act_id = Some(fib.activation_id);
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if let Some(act_id) = matched_act_id
                            && actor.wake_activation(act_id, &mut self.timer_wheel)
                        {
                            self.finish_wake_slot(slot_idx, 0, None);
                        }
                    }
                }
                dreamvm_core_actor::TIMER_KIND_CALL_DEADLINE => {
                    // OTP post-timeout reply check: drain and fold any queued signals for `slot_idx`
                    // FIRST so a reply or `'DOWN'` already in `PidSlot` wins the deadline tie-break!
                    self.drain_signals_for_slot(slot_idx);
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid == pid
                        && dreamvm_core_actor::retire_call_wait_timeout(
                            actor,
                            ev.aux,
                            &self.dir,
                            &mut self.timer_wheel,
                        )
                    {
                        self.finish_wake_slot(slot_idx, 0, None);
                    }
                }
                _ => {
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid == pid
                        && actor.hot.status == ActorStatus::WaitingTimer
                        && actor.hot.active_timer == ev.token
                    {
                        actor.hot.active_timer = TimerToken::NONE;
                        actor.invalidate_reply_alias();
                        let is_beam_wait_timeout = match &actor.exec.home {
                            ExecutionHome::Beam(beam) => {
                                let m = self
                                    .code_server
                                    .get_by_id(beam.active_mod_id)
                                    .unwrap_or(&beam.module);
                                m.insns.get(actor.hot.pc as usize).is_some_and(|insn| {
                                    insn.op_byte() == dreamvm_core_code::Opcode::BWaitTimeout as u8
                                })
                            }
                            _ => false,
                        };
                        if is_beam_wait_timeout {
                            actor.hot.pc = actor.hot.pc.saturating_add(1);
                        } else {
                            actor.exec.mailbox.push_back(RawWord::atom(ATOM_TIMEOUT));
                        }
                        actor.hot.status = ActorStatus::Runnable;
                        let qlen = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u32;
                        self.finish_wake_slot(slot_idx, 0, Some(qlen));
                    }
                }
            }
        }
        let mut reuse_timers = expired_batch;
        reuse_timers.clear();
        self.expired_timers = reuse_timers;
        if self.is_offline() {
            self.evacuate_offline_run_queue();
        }
    }
}

/// `normal`, `shutdown`, and `{shutdown, _}`: the exit reasons OTP does not
/// report as a crash (`proc_lib:crash_report/4`). Every other reason, including
/// a result a helper exits with (`exit({ok, Result})`), is abnormal.
fn is_normal_like_exit(reason: &DetachedTerm, atoms: &AtomTable) -> bool {
    if let Some(a) = reason.as_atom() {
        return a == ATOM_NORMAL || atoms.eq_str(a, "shutdown");
    }
    reason.with_read(|read, root| {
        read.tuple_arity(root) == Some(2)
            && read
                .tuple_element_1based(root, 1)
                .and_then(BrandWord::as_atom)
                .is_some_and(|a| atoms.eq_str(a, "shutdown"))
    })
}

/// The uncaught exception and the exit reason of an actor that faulted with
/// `code`, copied out of its heap. Each copy takes at most `budget()` words,
/// asked for again before the second copy so that it sees what the first used.
/// The exit reason leaves room for `exit_copies` copies of itself.
fn detach_fault_reasons(
    actor: &mut Actor,
    atoms: &AtomTable,
    code: u32,
    budget: impl Fn() -> usize,
    exit_copies: usize,
) -> Result<(Option<(u32, DetachedTerm)>, DetachedTerm), TermTooLarge> {
    let uncaught = if code == FAULT_UNCAUGHT_EXCEPTION {
        let class = actor.reg(0).as_atom().unwrap_or(ATOM_ERROR);
        let reason = actor.reg(1);
        let reason = DetachedTerm::from_owner_within(&mut actor.exec.heap, reason, budget())?;
        Some((class, reason))
    } else {
        None
    };
    let exit_reason = extract_actor_fault_reason(actor, atoms, code, budget() / exit_copies)?;
    Ok((uncaught, exit_reason))
}

/// The exit reason of an actor that faulted with `code`, copied out of its heap
/// in at most `max_words` words.
pub(crate) fn extract_actor_fault_reason(
    actor: &mut Actor,
    atoms: &AtomTable,
    code: u32,
    max_words: usize,
) -> Result<DetachedTerm, TermTooLarge> {
    if code == FAULT_UNCAUGHT_EXCEPTION {
        let class = actor.reg(0);
        let reason = actor.reg(1);
        let trace = actor.reg(2);
        if class == RawWord::atom(ATOM_EXIT) {
            return DetachedTerm::from_owner_within(&mut actor.exec.heap, reason, max_words);
        }
        // The wrapper tuple's heap growth comes out of the same budget.
        let wrapper = if class == RawWord::atom(ATOM_THROW) {
            6
        } else {
            3
        };
        let max_words = max_words
            .checked_sub(actor.exec.heap.young_growth(wrapper))
            .ok_or(TermTooLarge)?;
        if class == RawWord::atom(ATOM_THROW) {
            let nocatch = atoms.intern("nocatch");
            actor.exec.heap.reserve_young(wrapper);
            let idx0 = actor.exec.heap.young_top;
            actor.exec.heap.young[idx0] = RawWord::tuple_header(2);
            actor.exec.heap.young[idx0 + 1] = RawWord::atom(nocatch);
            actor.exec.heap.young[idx0 + 2] = reason;
            let inner = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx0);
            let idx1 = idx0 + 3;
            actor.exec.heap.young[idx1] = RawWord::tuple_header(2);
            actor.exec.heap.young[idx1 + 1] = inner;
            actor.exec.heap.young[idx1 + 2] = trace;
            actor.exec.heap.young_top = idx1 + 3;
            let outer = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx1);
            return DetachedTerm::from_owner_within(&mut actor.exec.heap, outer, max_words);
        }
        actor.exec.heap.reserve_young(wrapper);
        let idx = actor.exec.heap.young_top;
        actor.exec.heap.young[idx] = RawWord::tuple_header(2);
        actor.exec.heap.young[idx + 1] = reason;
        actor.exec.heap.young[idx + 2] = trace;
        actor.exec.heap.young_top = idx + 3;
        let pair = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        return DetachedTerm::from_owner_within(&mut actor.exec.heap, pair, max_words);
    }
    Ok(DetachedTerm::immediate(RawWord::small(code as i64)))
}

// ============================================================================
// Single-Seed Deterministic Multi-Scheduler `SimCluster`
// ============================================================================

/// The current `CodeServer` of a running cluster, for readers on other threads.
#[derive(Clone)]
pub struct CodeServerView(Arc<RwLock<Arc<CodeServer>>>);

impl CodeServerView {
    /// The code server as of the latest change.
    #[must_use]
    pub fn current(&self) -> Arc<CodeServer> {
        Arc::clone(&self.0.read().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Outcome of stepping a `SimCluster` under a bounded reduction fuel budget (`ISO-1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterFuelStep {
    /// All runnable processes parked or completed before exhausting `max_reds`.
    Quiescent { consumed_reds: u64 },
    /// The watched `target_actor` exited before exhausting `max_reds`.
    TargetCompleted { consumed_reds: u64 },
    /// `erlang:halt` terminated the VM with `status`.
    Halted { status: i32, consumed_reds: u64 },
    /// Preempted cleanly at a turn boundary after consuming `>= max_reds` reductions.
    FuelExhausted { consumed_reds: u64 },
    /// Terminated cleanly because `IsolateQuotaAccount` tripped `ExhaustionPolicy::TerminateIsolate`.
    QuotaTerminated { consumed_reds: u64 },
}

/// Errors reported when capturing resident actors for a `PrevalidatedBootImage`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotActorError {
    /// A resident actor is running a non-BEAM Rust home that cannot be frozen into `.rodata`.
    NonBeamHome { pid: RawWord },
    /// A resident actor has a live `HDR_MATCH_CTX` bitstring match cursor on its heap.
    LiveMatchContextOnHeap { pid: RawWord, word_idx: usize },
    /// A resident actor is mid-trap (`ParkedBif` / same-pid continuation) rather than parked
    /// cleanly, or holds a sequential-trace token the boot image cannot carry.
    TransientSuspensionActive { pid: RawWord },
    /// A resident actor migrated off its home scheduler shard prior to snapshot capture.
    MigratedSlotUnsupported { pid: RawWord },
}

/// Errors returned by [`SimCluster::restore_snapshot_actors`] when restored actor
/// coordinates do not agree with the cluster's scheduler topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotRestoreError {
    /// Actor `sched_id` is outside the cluster's `0..num_schedulers` shard range.
    SchedulerOutOfRange {
        pid: RawWord,
        sched_id: u16,
        num_schedulers: usize,
    },
    /// Actor `pid` does not match its `(sched_id, generation, slot_idx)` coordinate.
    PidCoordinateMismatch {
        pid: RawWord,
        sched_id: u16,
        generation: u16,
        slot_idx: u32,
    },
    /// Two restored actors claimed the same `(sched_id, slot_idx)` coordinate.
    DuplicateActorSlot {
        pid: RawWord,
        sched_id: u16,
        slot_idx: u32,
    },
}

/// Serializable subset of [`dreamvm_core_actor::ColdSuspendedState`] preserved across boot snapshots.
#[derive(Clone, Debug)]
pub struct ActorColdSnapshotMeta {
    pub bound_scheduler: u16,
    pub priority: dreamvm_core_actor::ProcessPriority,
    pub system_process: bool,
    pub outbound_monitors: Vec<OriginMonitor>,
    pub active_aliases: Vec<u64>,
    pub max_heap: MaxHeapSize,
    pub off_heap_message_queue: bool,
    pub min_heap_size: u64,
    pub fullsweep_after: Option<u32>,
    pub min_bin_vheap_size: u64,
    pub hibernated: Option<Hibernation>,
    pub error_handler: Option<u32>,
    pub sensitive: bool,
}

/// Compacted state of one resident BEAM actor exported for `PrevalidatedBootImage` (`SNAP-1`).
#[derive(Clone)]
pub struct ActorBootSnapshot {
    pub sched_id: u16,
    pub slot_idx: u32,
    pub generation: u16,
    pub initial_call: Option<(u32, u32, u8)>,
    pub pid: RawWord,
    pub status: ActorStatus,
    pub trap_exit: bool,
    pub gates: u32,
    pub pc: u32,
    pub reds: u32,
    pub total_reds: u64,
    pub timer_remaining_ms: Option<u64>,
    pub reply_alias_token: u64,
    pub msg_head: u32,
    pub save_cursor: u32,
    pub x: [RawWord; 6],
    pub y_top: u32,
    pub x_live: u16,
    pub x_ext: Vec<RawWord>,
    pub old_words: Vec<RawWord>,
    pub bins: Vec<Option<Arc<dreamvm_core_heap::region::TrackedBinBox>>>,
    pub cold_handles: Vec<dreamvm_core_heap::cold_resources::ColdHandleId>,
    pub group_leader: RawWord,
    pub process_dict: Vec<(RawWord, RawWord)>,
    pub mailbox_entries: Vec<RawWord>,
    pub mailbox_markers:
        [dreamvm_core_actor::RecvMarkerSlot; dreamvm_core_actor::RECV_MARKER_SLOTS],
    pub mailbox_unread_count: u32,
    pub mailbox_prio_count: u32,
    pub monitors: Vec<MonitorEntry>,
    pub links: Vec<RawWord>,
    pub active_mod_id: u32,
    pub call_frames: Vec<dreamvm_core_code::CallFrame>,
    pub catch_frames: Vec<dreamvm_core_code::CatchFrame>,
    pub saved_words: Vec<RawWord>,
    pub cold_meta: Option<ActorColdSnapshotMeta>,
}

/// Input record to rehydrate one resident BEAM actor inside [`SimCluster::restore_snapshot_actors`].
pub struct RestoredActorInput {
    pub sched_id: u16,
    pub slot_idx: u32,
    pub generation: u16,
    pub initial_call: Option<(u32, u32, u8)>,
    pub pid: RawWord,
    pub status: ActorStatus,
    pub trap_exit: bool,
    pub gates: u32,
    pub pc: u32,
    pub reds: u32,
    pub total_reds: u64,
    pub timer_remaining_ms: Option<u64>,
    pub reply_alias_token: u64,
    pub msg_head: u32,
    pub save_cursor: u32,
    pub x: [RawWord; 6],
    pub y_top: u32,
    pub x_live: u16,
    pub x_ext: Vec<RawWord>,
    pub old_space: dreamvm_core_heap::OldSpace,
    pub bins: Vec<Option<Arc<dreamvm_core_heap::region::TrackedBinBox>>>,
    pub cold_carriers: Vec<dreamvm_core_heap::cold_resources::ColdRef>,
    pub group_leader: RawWord,
    pub process_dict: Vec<(RawWord, RawWord)>,
    pub mailbox_entries: Vec<RawWord>,
    pub mailbox_markers:
        [dreamvm_core_actor::RecvMarkerSlot; dreamvm_core_actor::RECV_MARKER_SLOTS],
    pub mailbox_unread_count: u32,
    pub mailbox_prio_count: u32,
    pub monitors: Vec<MonitorEntry>,
    pub links: Vec<RawWord>,
    pub module: Arc<CodeModule>,
    pub active_mod_id: u32,
    pub call_frames: Vec<dreamvm_core_code::CallFrame>,
    pub catch_frames: Vec<dreamvm_core_code::CatchFrame>,
    pub saved_words: Vec<RawWord>,
    pub cold_meta: Option<ActorColdSnapshotMeta>,
}

/// Deterministic multi-scheduler discrete-event cluster:
/// - Schedules `N` `SchedulerShard`s via a seeded `SplitMix64` PRNG (`seed`),
/// - Jumps virtual time to the next timer epoch without real sleeping and services due
///   timers across all `N` `LocalTimerWheel`s,
/// - Guarantees bit-identical execution trajectories across replays with the same `seed`.
pub struct SimCluster {
    pub code_server: Arc<CodeServer>,
    pub atoms: Arc<AtomTable>,
    pub dir: Arc<PidSlotDirectory>,
    pub flight_ring: Arc<FlightRing>,
    pub default_gates: Arc<AtomicU32>,
    pub shards: Vec<SchedulerShard>,
    pub virtual_ms: u64,
    pub wake_epochs_ms: Vec<u64>,
    rng_state: u64,
    results: SharedCompletedRecords,
    active_on_loads: Vec<ActiveOnLoad>,
    halt_status: Option<i32>,
    target_actor: Option<RawWord>,
    /// The current `code_server`, published for readers off the driving thread.
    code_cell: Arc<RwLock<Arc<CodeServer>>>,
}

impl SimCluster {
    pub fn new(num_schedulers: usize, seed: u64) -> Self {
        Self::with_code_and_atoms(
            num_schedulers,
            seed,
            Arc::new(CodeServer::new()),
            Arc::new(AtomTable::with_bootstrap()),
        )
    }

    pub fn with_code_and_atoms(
        num_schedulers: usize,
        seed: u64,
        code_server: Arc<CodeServer>,
        atoms: Arc<AtomTable>,
    ) -> Self {
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let atom_local_node = atoms.intern("nonode@nohost");
        let dir = PidSlotDirectory::new(num_schedulers, atom_kill, atom_killed, atom_noproc);
        dir.set_local_node_atom(atom_local_node);
        let count = dir.num_schedulers();
        let flight_ring = Arc::new(FlightRing::with_capacity_pow2(512));
        let default_gates = Arc::new(AtomicU32::new(0));
        let results: SharedCompletedRecords = Arc::default();
        let shards = (0..count)
            .map(|i| {
                SchedulerShard::with_observability(
                    i as u16,
                    0,
                    Arc::clone(&dir),
                    Arc::clone(&code_server),
                    Arc::clone(&atoms),
                    Arc::clone(&flight_ring),
                    Arc::clone(&default_gates),
                    Some(Arc::clone(&results)),
                )
            })
            .collect();
        let code_cell = Arc::new(RwLock::new(Arc::clone(&code_server)));
        install_spawn_heap_resolver(&dir, &code_cell);
        Self {
            code_cell,
            code_server,
            atoms,
            dir,
            flight_ring,
            default_gates,
            shards,
            virtual_ms: 0,
            wake_epochs_ms: Vec::new(),
            rng_state: seed ^ 0x9E37_79B9_7F4A_7C15,
            results,
            active_on_loads: Vec::new(),
            halt_status: None,
            target_actor: None,
        }
    }

    /// Sets an optional root actor PID; when set, `run_until_quiescent_with` returns as soon
    /// as `pid` records a completion outcome, keeping background servers (`user`, `init`,
    /// supervisors) alive for subsequent steps in the same `SimCluster`.
    pub fn set_target_actor(&mut self, pid: Option<RawWord>) {
        self.target_actor = pid;
    }

    #[inline]
    pub const fn halt_status(&self) -> Option<i32> {
        self.halt_status
    }

    #[inline]
    pub const fn virtual_ms(&self) -> u64 {
        self.virtual_ms
    }

    pub fn clear_halt_status(&mut self) {
        if self.halt_status.take().is_some() {
            self.abandon_code_work();
            self.code_server.resume_code_op_watches();
        }
        for shard in &mut self.shards {
            shard.halt_status = None;
        }
    }

    pub fn set_default_gates(&self, gates: u32) {
        self.default_gates.store(gates, Ordering::Release);
    }

    /// Installs a host-enforced [`dreamvm_core_bif::SandboxPolicy`] on this cluster's `CodeServer`.
    pub fn set_sandbox_policy(&self, policy: dreamvm_core_bif::SandboxPolicy) {
        self.code_server.set_sandbox_policy(policy);
    }

    /// Installs a monotonic [`dreamvm_core_bif::SandboxSurface`] on this cluster's `CodeServer`.
    pub fn set_sandbox_surface(&self, surface: dreamvm_core_bif::SandboxSurface) {
        self.code_server.set_sandbox_surface(surface);
    }

    /// Returns the cluster's active [`dreamvm_core_bif::SandboxPolicy`].
    #[must_use]
    pub fn sandbox_policy(&self) -> dreamvm_core_bif::SandboxPolicy {
        self.code_server.sandbox_policy()
    }

    /// Validates `preemption` against the active [`dreamvm_core_bif::SandboxPolicy`] and fuel state.
    pub fn validate_fuel_and_preemption(
        &self,
        preemption: dreamvm_core_actor::SlicePreemptionPolicy,
        has_fuel: bool,
    ) -> Result<(), dreamvm_core_bif::SandboxPolicyError> {
        self.code_server.sandbox_policy().validate_preemption(
            preemption == dreamvm_core_actor::SlicePreemptionPolicy::Cooperative,
            has_fuel,
        )
    }

    /// Checked variant of [`SimCluster::run_with_fuel_and_quota`] rejecting
    /// `SlicePreemptionPolicy::Cooperative` with finite fuel below `TrustedNode`.
    pub fn run_with_fuel_and_policy<'a>(
        &mut self,
        max_reds: u64,
        preemption: dreamvm_core_actor::SlicePreemptionPolicy,
        custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> Result<ClusterFuelStep, dreamvm_core_bif::SandboxPolicyError> {
        self.validate_fuel_and_preemption(preemption, true)?;
        Ok(self.run_with_fuel_and_quota(max_reds, custom_beam))
    }

    /// Reseeds the cluster's `SplitMix64` scheduler selection PRNG (used by `CoreVm::from_snapshot`
    /// so cloned runtime instances never share identical PRNG sequences unless `DeterministicSim` is set).
    pub fn reseed_rng(&mut self, seed: u64) {
        self.rng_state = seed ^ 0x9E37_79B9_7F4A_7C15;
    }

    /// Sum of reductions recorded across all scheduler shards in [`PidSlotDirectory`].
    #[must_use]
    pub fn total_reductions(&self) -> u64 {
        self.dir
            .shards
            .iter()
            .map(|s| s.stats.reductions())
            .fold(0u64, u64::wrapping_add)
    }

    /// Steps the cluster under a strict `max_reds` reduction fuel budget and optional active
    /// `IsolateQuotaAccount`, returning cleanly at a `TurnOutcome` boundary.
    pub fn run_with_fuel_and_quota<'a>(
        &mut self,
        max_reds: u64,
        mut custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> ClusterFuelStep {
        let max_reds = self
            .code_server
            .sandbox_policy()
            .max_fuel
            .map_or(max_reds, |cap| max_reds.min(cap));
        let mut consumed: u64 = 0;
        let mut timer_advances = 0usize;
        let mut ready_scheds: Vec<usize> = Vec::with_capacity(self.shards.len());

        loop {
            if dreamvm_core_heap::quota::has_active_isolate_quota()
                && dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.is_terminated_by_quota()
                })
                .unwrap_or(false)
            {
                return ClusterFuelStep::QuotaTerminated {
                    consumed_reds: consumed,
                };
            }
            if self.dir.is_real_time_clock() {
                let now_ms = self.dir.current_clock_ms();
                self.virtual_ms = now_ms;
                let _ = self.dir.advance_bif_timers_to(now_ms);
                for shard in &mut self.shards {
                    shard.advance_timers_to(now_ms);
                }
            }
            for _ in 0..64 {
                for shard in &mut self.shards {
                    shard.drain_spawns_and_signals();
                }
                if dreamvm_core_heap::quota::has_active_isolate_quota()
                    && dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.is_terminated_by_quota()
                    })
                    .unwrap_or(false)
                {
                    return ClusterFuelStep::QuotaTerminated {
                        consumed_reds: consumed,
                    };
                }
                let code_progressed = self.service_code_traps();
                if let Some(code) = self.halt_status {
                    return ClusterFuelStep::Halted {
                        status: code,
                        consumed_reds: consumed,
                    };
                }
                if self
                    .target_actor
                    .is_some_and(|pid| self.has_completed_record(pid))
                {
                    return ClusterFuelStep::TargetCompleted {
                        consumed_reds: consumed,
                    };
                }
                if !code_progressed
                    && !self
                        .shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                {
                    break;
                }
            }

            ready_scheds.clear();
            for (idx, shard) in self.shards.iter().enumerate() {
                if !shard.run_queue.is_empty() {
                    ready_scheds.push(idx);
                }
            }

            if ready_scheds.is_empty() {
                let earliest = self.earliest_deadline_ms();
                if self.dir.is_real_time_clock() {
                    let waiting_target = self
                        .target_actor
                        .is_some_and(|pid| !self.has_completed_record(pid));
                    if !waiting_target && earliest.is_none() && self.active_on_loads.is_empty() {
                        return ClusterFuelStep::Quiescent {
                            consumed_reds: consumed,
                        };
                    }
                    let now_ms = self.dir.current_clock_ms();
                    if let Some(d) = earliest
                        && d <= now_ms
                    {
                        continue;
                    }
                    if consumed >= max_reds {
                        return ClusterFuelStep::FuelExhausted {
                            consumed_reds: consumed,
                        };
                    }
                    let wait_ms = earliest
                        .map(|d| d.saturating_sub(now_ms).clamp(1, 10))
                        .unwrap_or(5);
                    self.dir.shards[0].park(
                        Duration::from_millis(wait_ms),
                        self.dir.statistics.msacc_enabled(),
                    );
                    continue;
                }
                if timer_advances >= 4096 {
                    return ClusterFuelStep::Quiescent {
                        consumed_reds: consumed,
                    };
                }
                let Some(next_ms) = earliest else {
                    return ClusterFuelStep::Quiescent {
                        consumed_reds: consumed,
                    };
                };
                if self.target_actor.is_none() && next_ms > self.virtual_ms {
                    return ClusterFuelStep::Quiescent {
                        consumed_reds: consumed,
                    };
                }
                timer_advances += 1;
                let target_ms = next_ms.max(self.virtual_ms);
                self.virtual_ms = target_ms;
                self.wake_epochs_ms.push(target_ms);
                let fired_bif = self.dir.advance_bif_timers_to(target_ms);
                for shard in &mut self.shards {
                    shard.advance_timers_to(target_ms);
                }
                if fired_bif == 0 && self.shards.iter().all(|s| !s.has_work()) {
                    return ClusterFuelStep::Quiescent {
                        consumed_reds: consumed,
                    };
                }
                continue;
            }

            if consumed >= max_reds {
                return ClusterFuelStep::FuelExhausted {
                    consumed_reds: consumed,
                };
            }

            let remaining = max_reds - consumed;
            let slice_budget = remaining.clamp(1, 4_000) as u32;
            let pick = (self.next_u64() as usize) % ready_scheds.len();
            let sched_idx = ready_scheds[pick];
            let before_reds = self.total_reductions();
            let stepped =
                self.shards[sched_idx].step_one_turn_with(slice_budget, custom_beam.as_deref_mut());
            let delta = self.total_reductions().wrapping_sub(before_reds);
            if stepped {
                let turn_fuel = if self.dir.is_real_time_clock() {
                    let cpu_reds = self.shards[sched_idx].last_turn_elapsed_ns
                        / dreamvm_core_bif::registry::TARGET_NS_PER_RED;
                    delta.max(cpu_reds).max(1)
                } else {
                    delta.max(1)
                };
                consumed = consumed.saturating_add(turn_fuel);
                if let Some(code) = self.shards[sched_idx].halt_status {
                    self.halt_status = Some(code);
                    return ClusterFuelStep::Halted {
                        status: code,
                        consumed_reds: consumed,
                    };
                }
            }
            if dreamvm_core_heap::quota::has_active_isolate_quota()
                && dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.is_terminated_by_quota()
                })
                .unwrap_or(false)
            {
                return ClusterFuelStep::QuotaTerminated {
                    consumed_reds: consumed,
                };
            }
            if self
                .target_actor
                .is_some_and(|pid| self.has_completed_record(pid))
            {
                return ClusterFuelStep::TargetCompleted {
                    consumed_reds: consumed,
                };
            }
            if consumed >= max_reds {
                return ClusterFuelStep::FuelExhausted {
                    consumed_reds: consumed,
                };
            }
        }
    }

    /// Compacts all live resident BEAM actors into `SPACE_OLD` (`0` `HDR_MATCH_CTX` words) and
    /// exports their state for `PrevalidatedBootImage` capture (`SNAP-1`).
    pub fn compact_and_export_snapshot_actors(
        &mut self,
    ) -> Result<Vec<ActorBootSnapshot>, SnapshotActorError> {
        for _ in 0..8 {
            for shard in &mut self.shards {
                shard.drain_spawns_and_signals();
            }
            if !self.service_code_traps()
                && !self
                    .shards
                    .iter()
                    .any(SchedulerShard::has_pending_inbox_work)
            {
                break;
            }
        }
        let rand_seed_key = self.atoms.lookup("rand_seed").map(RawWord::atom);
        let lit_snap = self.code_server.literal_pool().snapshot();
        // Establish the whole roster's eligibility before any resident is compacted, so a
        // refusal leaves every actor as it was.
        let mut roster: Vec<(usize, u32, u16)> = Vec::new();
        for (shard_idx, shard) in self.shards.iter_mut().enumerate() {
            let mut active = shard.active_slot_indices.clone();
            active.sort_unstable();
            for slot_idx in active {
                let sched_id = shard.sched_id;
                let Some(Some(actor)) = shard.slots.get_mut(slot_idx as usize) else {
                    continue;
                };
                if matches!(
                    actor.hot.status,
                    ActorStatus::Completed | ActorStatus::Faulted
                ) {
                    continue;
                }
                let pid = actor.hot.pid;
                let Some((p_sched, generation, p_slot)) = pid.as_pid() else {
                    return Err(SnapshotActorError::NonBeamHome { pid });
                };
                if p_sched != sched_id || p_slot != slot_idx {
                    return Err(SnapshotActorError::MigratedSlotUnsupported { pid });
                }
                // A sequential-trace token has no place in the boot image, which would
                // restore the actor without it.
                if let Some(cold) = actor.exec.cold_suspended.as_ref()
                    && (cold.parked_bif.is_some()
                        || !cold.caller_frames.is_empty()
                        || cold.staged_native_entry.is_some()
                        || cold.pending_service_step.is_some()
                        || cold.process_info_wait.is_some()
                        || cold.port_control_wait.is_some()
                        || !cold.call_waits.is_empty()
                        || cold.seq_token.is_some())
                {
                    return Err(SnapshotActorError::TransientSuspensionActive { pid });
                }
                if !matches!(actor.exec.home, ExecutionHome::Beam(_)) {
                    return Err(SnapshotActorError::NonBeamHome { pid });
                }
                // The compaction refuses a live match context only after it has begun
                // moving this actor, so every resident is checked before any is touched.
                if let Some(word_idx) = first_live_match_context(actor) {
                    return Err(SnapshotActorError::LiveMatchContextOnHeap { pid, word_idx });
                }
                roster.push((shard_idx, slot_idx, generation));
            }
        }
        let mut out = Vec::new();
        for (shard_idx, slot_idx, generation) in roster {
            let shard = &mut self.shards[shard_idx];
            let sched_id = shard.sched_id;
            {
                let Some(Some(actor)) = shard.slots.get_mut(slot_idx as usize) else {
                    continue;
                };
                let pid = actor.hot.pid;
                let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                    return Err(SnapshotActorError::NonBeamHome { pid });
                };
                actor.exec.heap.lit = lit_snap.clone();
                let hot_x = &mut actor.hot.x;
                let x_ext = &mut actor.exec.x_ext;
                let saved_words = &mut beam.saved_words;
                let mailbox = &mut actor.exec.mailbox;
                let msg_head = actor.hot.msg_head;
                if let Err(word_idx) = actor.exec.heap.compact_into_old_for_snapshot(|relocate| {
                    visit_snapshot_roots(hot_x, x_ext, saved_words, mailbox, msg_head, relocate);
                }) {
                    return Err(SnapshotActorError::LiveMatchContextOnHeap { pid, word_idx });
                }
                let frame_base = beam
                    .call_frames
                    .last()
                    .map_or(0, |f| f.saved_base as usize)
                    .min(beam.saved_words.len());
                beam.young_stack_watermark = frame_base;
                beam.ic_table.fill(0);
                actor.hot.young_top = 0;
                actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;

                let timer_remaining_ms = if actor.hot.active_timer.is_some() {
                    let rem = shard.timer_wheel.cancel(actor.hot.active_timer);
                    if let Some(ms) = rem {
                        actor.hot.active_timer = shard.timer_wheel.schedule(ms, pid.0);
                    }
                    rem
                } else {
                    None
                };

                let initial_call = self
                    .dir
                    .slot_for_pid(pid)
                    .and_then(|slot| slot.initial_call());
                let bins = actor.exec.heap.bins.export_snapshot_slots();
                let cold_handles = actor.exec.heap.cold.export_handle_ids();
                let cold_meta = actor
                    .exec
                    .cold_suspended
                    .as_ref()
                    .map(|c| ActorColdSnapshotMeta {
                        bound_scheduler: c.bound_scheduler,
                        priority: c.priority,
                        system_process: c.system_process,
                        outbound_monitors: c.outbound_monitors.to_vec(),
                        active_aliases: c.active_aliases.to_vec(),
                        max_heap: c.max_heap,
                        off_heap_message_queue: c.off_heap_message_queue,
                        min_heap_size: c.min_heap_size,
                        fullsweep_after: c.fullsweep_after,
                        min_bin_vheap_size: c.min_bin_vheap_size,
                        hibernated: c.hibernated,
                        error_handler: c.error_handler,
                        sensitive: c.sensitive,
                    });
                out.push(ActorBootSnapshot {
                    sched_id,
                    slot_idx,
                    generation,
                    initial_call,
                    pid,
                    status: actor.hot.status,
                    trap_exit: actor.hot.trap_exit,
                    gates: actor.hot.gates,
                    pc: actor.hot.pc,
                    reds: actor.hot.reds,
                    total_reds: actor.hot.total_reds,
                    timer_remaining_ms,
                    reply_alias_token: actor.hot.reply_alias_token,
                    msg_head: actor.hot.msg_head,
                    save_cursor: actor.hot.save_cursor,
                    x: actor.hot.x,
                    y_top: actor.hot.y_top,
                    x_live: actor.hot.x_live,
                    x_ext: actor.exec.x_ext.to_vec(),
                    old_words: actor.exec.heap.old.as_slice().to_vec(),
                    bins,
                    cold_handles,
                    group_leader: actor.exec.heap.group_leader,
                    // The image leaves out each process's cached `rand_seed`, so every
                    // restored VM seeds its own `rand` state. The source process keeps
                    // its seed: capture changes nothing a process can observe.
                    process_dict: actor
                        .exec
                        .heap
                        .process_dict_slice()
                        .iter()
                        .filter(|&&(key, _)| Some(key) != rand_seed_key)
                        .copied()
                        .collect(),
                    mailbox_entries: actor.exec.mailbox.entries.to_vec(),
                    mailbox_markers: actor.exec.mailbox.markers(),
                    mailbox_unread_count: actor.exec.mailbox.unread_count_raw(),
                    mailbox_prio_count: actor.exec.mailbox.prio_count(),
                    monitors: actor.exec.monitors.to_vec(),
                    links: actor.exec.links.to_vec(),
                    active_mod_id: beam.active_mod_id,
                    call_frames: beam.call_frames.to_vec(),
                    catch_frames: beam.catch_frames.to_vec(),
                    saved_words: beam.saved_words.to_vec(),
                    cold_meta,
                });
            }
        }
        Ok(out)
    }

    /// Rehydrates resident BEAM actors from `PrevalidatedBootImage` (`OldSpace::StaticBorrowed` or
    /// `OldSpace::SharedSlice`) at their exact `(sched_id, slot_idx, generation)` coordinates.
    /// Seeds the cluster's initial virtual clock and every shard's timer wheel to `now_ms`
    /// before restoring `WaitingTimer` actors from a boot snapshot.
    pub fn seed_initial_clock_ms(&mut self, now_ms: u64) {
        self.virtual_ms = self.virtual_ms.max(now_ms);
        self.dir.seed_virtual_clock_ms(now_ms);
        for shard in &mut self.shards {
            shard.timer_wheel.current_ms = shard.timer_wheel.current_ms.max(now_ms);
        }
    }

    pub fn restore_snapshot_actors(
        &mut self,
        actors: Vec<RestoredActorInput>,
        reg_names: &[(u32, RawWord)],
    ) -> Result<(), SnapshotRestoreError> {
        let num_schedulers = self.shards.len().min(self.dir.shards.len());
        let mut seen_slots: HashSet<(u16, u32)> = HashSet::with_capacity(actors.len());
        for item in &actors {
            if usize::from(item.sched_id) >= num_schedulers {
                return Err(SnapshotRestoreError::SchedulerOutOfRange {
                    pid: item.pid,
                    sched_id: item.sched_id,
                    num_schedulers,
                });
            }
            if item.pid.as_pid() != Some((item.sched_id, item.generation, item.slot_idx)) {
                return Err(SnapshotRestoreError::PidCoordinateMismatch {
                    pid: item.pid,
                    sched_id: item.sched_id,
                    generation: item.generation,
                    slot_idx: item.slot_idx,
                });
            }
            if !seen_slots.insert((item.sched_id, item.slot_idx)) {
                return Err(SnapshotRestoreError::DuplicateActorSlot {
                    pid: item.pid,
                    sched_id: item.sched_id,
                    slot_idx: item.slot_idx,
                });
            }
        }
        type SnapshotSlotCoord = (u16, u32, u16, Option<(u32, u32, u8)>);
        let live_slots: Vec<SnapshotSlotCoord> = actors
            .iter()
            .map(|a| (a.sched_id, a.slot_idx, a.generation, a.initial_call))
            .collect();
        self.dir.restore_snapshot_directory(&live_slots, reg_names);
        let lit_snap = self.code_server.literal_pool().snapshot();

        for item in actors {
            let sched_idx = usize::from(item.sched_id);
            let shard = &mut self.shards[sched_idx];
            shard.register_active_slot(item.slot_idx);

            let young_cap = item
                .cold_meta
                .as_ref()
                .filter(|c| c.hibernated.is_some())
                .map_or(64, |_| 8);
            let mut heap =
                RegionOwner::from_snapshot_old_space(young_cap, item.old_space, lit_snap.clone());
            heap.bins = dreamvm_core_heap::region::OffHeapBinTable::from_snapshot_slots(item.bins);
            heap.cold = dreamvm_core_heap::cold_resources::ColdCustodyTable::from_snapshot_carriers(
                item.cold_carriers,
            );
            heap.group_leader = item.group_leader;
            if !item.process_dict.is_empty() {
                let dict = heap.process_dict_vec_mut();
                dict.extend_from_slice(&item.process_dict);
            }

            let mut x_ext_vec = Vec::with_capacity_in(item.x_ext.len(), OriginAlloc::new());
            x_ext_vec.extend_from_slice(&item.x_ext);

            let mailbox = dreamvm_core_actor::MailboxQueue::from_snapshot_parts(
                &item.mailbox_entries,
                item.mailbox_markers,
                item.mailbox_unread_count,
                item.mailbox_prio_count,
            );
            let mut monitors = Vec::with_capacity_in(item.monitors.len(), OriginAlloc::new());
            monitors.extend_from_slice(&item.monitors);
            let mut links = Vec::with_capacity_in(item.links.len(), OriginAlloc::new());
            links.extend_from_slice(&item.links);

            let mut cold_flag = 0u8;
            let cold_suspended = item.cold_meta.map(|meta| {
                cold_flag = 1;
                let mut cold = dreamvm_core_actor::ColdSuspendedState::new_empty();
                cold.bound_scheduler = meta.bound_scheduler;
                cold.priority = meta.priority;
                cold.system_process = meta.system_process;
                cold.outbound_monitors
                    .extend_from_slice(&meta.outbound_monitors);
                cold.active_aliases.extend_from_slice(&meta.active_aliases);
                cold.max_heap = meta.max_heap;
                cold.off_heap_message_queue = meta.off_heap_message_queue;
                cold.min_heap_size = meta.min_heap_size;
                cold.fullsweep_after = meta.fullsweep_after;
                cold.min_bin_vheap_size = meta.min_bin_vheap_size;
                cold.hibernated = meta.hibernated;
                cold.error_handler = meta.error_handler;
                cold.sensitive = meta.sensitive;
                cold
            });

            let mut call_frames = Vec::with_capacity_in(item.call_frames.len(), OriginAlloc::new());
            call_frames.extend_from_slice(&item.call_frames);
            let mut catch_frames =
                Vec::with_capacity_in(item.catch_frames.len(), OriginAlloc::new());
            catch_frames.extend_from_slice(&item.catch_frames);
            let mut saved_words = Vec::with_capacity_in(item.saved_words.len(), OriginAlloc::new());
            saved_words.extend_from_slice(&item.saved_words);
            let watermark = call_frames
                .last()
                .map_or(0, |f| f.saved_base as usize)
                .min(saved_words.len());

            let active_timer = match item.timer_remaining_ms {
                Some(ms) if item.status == ActorStatus::WaitingTimer => {
                    shard.timer_wheel.schedule(ms, item.pid.0)
                }
                _ => TimerToken::NONE,
            };
            let young_limit = heap.young_alloc_limit() as u32;
            let actor = Actor {
                hot: dreamvm_core_actor::ActorHot {
                    pid: item.pid,
                    status: item.status,
                    home_tag: HomeTag::Beam,
                    cold_flag,
                    trap_exit: item.trap_exit,
                    gates: item.gates,
                    pc: item.pc,
                    reds: item.reds,
                    total_reds: item.total_reds,
                    active_timer,
                    reply_alias_token: item.reply_alias_token,
                    young_top: 0,
                    young_limit,
                    msg_head: item.msg_head,
                    save_cursor: item.save_cursor,
                    x: item.x,
                    y_top: item.y_top,
                    x_live: item.x_live,
                    run_link_prev: u32::MAX,
                    run_link_next: u32::MAX,
                },
                exec: dreamvm_core_actor::ActorColdExec {
                    x_ext: x_ext_vec.into_boxed_slice(),
                    heap,
                    mailbox,
                    monitors,
                    links,
                    cold_suspended,
                    home: ExecutionHome::Beam(dreamvm_core_actor::BeamHome {
                        module: item.module,
                        active_mod_id: item.active_mod_id,
                        initial_slack_compacted: true,
                        ic_table: Vec::new_in(OriginAlloc::new()),
                        call_frames,
                        catch_frames,
                        saved_words,
                        young_stack_watermark: watermark,
                    }),
                    gc_reductions: 0,
                },
            };
            if item.status == ActorStatus::Runnable {
                shard.run_queue.push_back(item.slot_idx);
            }
            if let Some(slot_mut) = shard.slots.get_mut(item.slot_idx as usize) {
                *slot_mut = Some(actor);
            }
        }
        Ok(())
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn spawn_beam_mfa(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
    ) -> RawWord {
        self.spawn_beam_mfa_with(mod_name, fun_name, args, SpawnMemOpts::default())
    }

    /// [`Self::spawn_beam_mfa`] for a host call that must respect the process limit:
    /// `Err(SpawnRefusal::ProcessLimit)` at `+P`, with no process created.
    pub fn try_spawn_beam_mfa(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
    ) -> Result<RawWord, SpawnRefusal> {
        let reserved = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        Ok(self.enqueue_beam_mfa(reserved, mod_name, fun_name, args, SpawnMemOpts::default()))
    }

    /// Spawns one of the system processes boot starts (`erl_system_process_otp`),
    /// which `erts_internal:is_system_process/1` reports, at `priority`.
    pub fn spawn_system_beam_mfa(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        priority: dreamvm_core_actor::ProcessPriority,
    ) -> RawWord {
        let mem_opts = SpawnMemOpts {
            system: true,
            priority,
            ..SpawnMemOpts::default()
        };
        self.spawn_beam_mfa_with(mod_name, fun_name, args, mem_opts)
    }

    fn spawn_beam_mfa_with(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        mem_opts: SpawnMemOpts,
    ) -> RawWord {
        let reserved = if mem_opts.system {
            self.dir.reserve_pid_local_or_round_robin(0)
        } else {
            self.dir.reserve_pid_round_robin()
        };
        self.enqueue_beam_mfa(reserved, mod_name, fun_name, args, mem_opts)
    }

    fn enqueue_beam_mfa(
        &mut self,
        (sched_id, pid, slot_idx): (u16, RawWord, u32),
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        mem_opts: SpawnMemOpts,
    ) -> RawWord {
        let mod_atom = self.atoms.intern(mod_name);
        let fun_atom = self.atoms.intern(fun_name);
        if let (Ok(arity), Some(slot)) = (u8::try_from(args.len()), self.dir.slot_for_pid(pid)) {
            slot.set_initial_call(mod_atom, fun_atom, arity);
        }
        self.watch_result(pid);
        let det_args = detached_list(args, &self.code_server);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::BeamMfa {
                mod_atom,
                fun_atom,
                args: det_args,
                arity: args.len(),
            },
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 0,
            mem_opts,
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_rust_async(&mut self, body: Box<dyn AsyncActorBody>) -> RawWord {
        let reserved = self.dir.reserve_pid_round_robin();
        self.enqueue_rust_async(reserved, body)
    }

    /// [`Self::spawn_rust_async`] for a host call that must respect the process limit.
    pub fn try_spawn_rust_async(
        &mut self,
        body: Box<dyn AsyncActorBody>,
    ) -> Result<RawWord, SpawnRefusal> {
        let reserved = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        Ok(self.enqueue_rust_async(reserved, body))
    }

    fn enqueue_rust_async(
        &mut self,
        (sched_id, pid, slot_idx): (u16, RawWord, u32),
        body: Box<dyn AsyncActorBody>,
    ) -> RawWord {
        self.watch_result(pid);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustHome(body),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_async_future<F, Fut>(&mut self, factory: F) -> RawWord
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let (sched_id, pid, slot_idx) = self.dir.reserve_pid_round_robin();
        self.watch_result(pid);
        let fh = Box::new(AsyncFutureHome::new(pid, Arc::clone(&self.dir), factory));
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFuture(fh),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_service<S: TypedGenServer>(&mut self, state: S) -> RawWord {
        let (sched_id, pid, slot_idx) = self.dir.reserve_pid_round_robin();
        self.watch_result(pid);
        let svc: Box<dyn ServiceHomeObj> = ServiceHome::boxed(state);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustService(svc),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_fiber<C: FiberCoroutine>(&mut self, coro: C) -> RawWord {
        let (sched_id, pid, slot_idx) = self.dir.reserve_pid_round_robin();
        self.watch_result(pid);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFiber(Box::new(coro)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    /// Migrates `pid` onto `dest_sched` now, with the same eligibility rule the
    /// run loop applies when it hands a process to its bound scheduler
    /// (`SchedulerShard::bound_elsewhere`): a runnable (non-code-parked) BEAM
    /// process between turns with no timeout armed on this scheduler's timer
    /// wheel. The pid keeps naming its first scheduler; the source scheduler's
    /// run queue is scrubbed of the slot before handoff, signals follow the
    /// route `dest_sched` adopts when it takes the process in, and the runnable
    /// actor joins `dest_sched`'s run queue. Returns `Ok(true)` when the actor
    /// resides on `dest_sched` after the call (including when it was already
    /// there) and `Ok(false)` when the actor exists but the move cannot be
    /// taken now (`dest_sched` names no configured scheduler, the actor is not
    /// runnable or is code-parked, it is a Rust home attached to its scheduler,
    /// a timeout is armed, or a continuation is suspended). Rejects
    /// scheduler-pinned `FiberHome` actors with
    /// `Err(MigrationError::PinnedFiberSystemLimit)` and unknown or vacant
    /// pids with `Err(MigrationError::ActorNotFound)`.
    pub fn try_migrate_actor(
        &mut self,
        pid: RawWord,
        dest_sched: u16,
    ) -> Result<bool, MigrationError> {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let Some((src_sched, slot_idx)) = self.dir.slot_for_pid(pid).map(|slot| slot.route())
        else {
            return Err(MigrationError::ActorNotFound);
        };
        let Some(actor) = self
            .shards
            .get(src_sched as usize)
            .and_then(|s| s.slots.get(slot_idx as usize))
            .and_then(|o| o.as_ref())
        else {
            return Err(MigrationError::ActorNotFound);
        };
        if actor.is_scheduler_pinned() {
            return Err(MigrationError::PinnedFiberSystemLimit);
        }
        if dest_sched == src_sched {
            return Ok(true);
        }
        let is_runnable = actor.hot.status == ActorStatus::Runnable
            && !actor
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.parked_on_code_op);
        if dest_sched as usize >= self.shards.len()
            || !is_runnable
            || !SchedulerShard::can_emigrate_actor(actor)
        {
            return Ok(false);
        }
        self.shards[src_sched as usize]
            .run_queue
            .retain(|&queued_slot| queued_slot != slot_idx);
        self.shards[src_sched as usize].emigrate(slot_idx, dest_sched);
        self.shards[dest_sched as usize].adopt_immigrants();
        Ok(true)
    }

    pub fn send_external(&self, target_pid: RawWord, payload: DetachedTerm) -> bool {
        self.dir.send_signal(
            target_pid,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        )
    }

    pub fn exit_external(&self, target_pid: RawWord, reason: DetachedTerm) -> bool {
        let direct_kill = reason.as_atom() == Some(self.dir.atom_kill);
        self.dir.send_signal(
            target_pid,
            SignalEnvelope::Exit {
                from: RawWord::nil(),
                reason,
                linked: false,
                direct_kill,
                seq_token: None,
            },
        )
    }

    /// The exit record of a host-spawned process, once it has exited.
    pub fn completed_record(&self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(pid)
            .cloned()
    }

    /// Whether a host-spawned process has exited and left its record.
    #[must_use]
    pub fn has_completed_record(&self, pid: RawWord) -> bool {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(pid)
            .is_some()
    }

    /// Whether a host-spawned process has exited, left its record, and finished its
    /// post-exit subsystem hooks so external waiters may wake safely.
    #[must_use]
    pub fn is_completed_waiter_ready(&self, pid: RawWord) -> bool {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_waiter_ready(pid)
    }

    /// Removes and returns the exit record of a host-spawned process.
    pub fn take_completed_record(&self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(pid)
    }

    /// Stops watching `pid` and discards any recorded exit record. The record is
    /// dropped after the lock is released: dropping its terms can run a resource
    /// destructor that reads these records.
    pub fn discard_completed_record(&self, pid: RawWord) {
        let removed = self
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .discard(pid);
        drop(removed);
    }

    /// Returns `(watched_count, completed_count)` in this cluster's host result table.
    #[must_use]
    pub fn result_watch_and_completed_counts(&self) -> (usize, usize) {
        let guard = self.results.lock().unwrap_or_else(|e| e.into_inner());
        (guard.watched.len(), guard.done.len())
    }

    /// Terminates and reaps an unfinished host-spawned call process and discards its result watch.
    pub fn abort_call_actor(&mut self, pid: RawWord) {
        self.discard_completed_record(pid);
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let kill = DetachedTerm::immediate(RawWord::atom(self.dir.atom_kill));
        let _ = self.exit_external(pid, kill);
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
            shard.run_queue.retain(|&slot_idx| {
                shard
                    .slots
                    .get(slot_idx as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|a| a.hot.pid != pid)
            });
        }
        self.discard_completed_record(pid);
    }

    fn watch_result(&self, pid: RawWord) {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch(pid);
    }

    /// A function that watches a pid's exit, answering whether the call began
    /// the watch (see [`CompletedRecords::watch`]).
    pub(crate) fn watch_fn(&self) -> Arc<dyn Fn(RawWord) -> bool + Send + Sync> {
        let res = Arc::clone(&self.results);
        Arc::new(move |pid: RawWord| res.lock().unwrap_or_else(|e| e.into_inner()).watch(pid))
    }

    /// Drops every recorded exit record, after releasing the lock.
    pub fn clear_completed_records(&self) {
        let removed = self
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        drop(removed);
    }

    /// Follows the image [`Self::stage_beam_on_load`] just staged until `owner` has run its
    /// `on_load` function.
    fn track_on_load(&mut self, module: u32, owner: RawWord, requester: OnLoadRequester) {
        let Some(mod_id) = self.code_server.pending_id_owned_by(module, owner) else {
            return;
        };
        self.active_on_loads.push(ActiveOnLoad {
            module,
            mod_id,
            owner,
            requester,
        });
    }

    /// Discards the images whose `on_load` function a halt interrupted, and reopens the old
    /// generation that a purge had closed.
    fn abandon_code_work(&mut self) {
        let mut settled = self.code_server.stop_code_op_watches();
        if self.code_server.purge_prepared().is_some()
            && let Some((module, _)) = self.mutate_code_server(CodeServer::abort_prepared_purge)
        {
            for shard in &mut self.shards {
                shard.wake_load_binary_waiters(module, false);
            }
        }
        for active in core::mem::take(&mut self.active_on_loads) {
            self.abort_call_actor(active.owner);
            self.mutate_code_server(|cs| cs.finish_on_load(active.module, active.mod_id, false));
            if let OnLoadRequester::Load(Some(receipt)) = active.requester {
                settled.extend(active.load_answer(receipt, false).record(&self.code_server));
            }
            for shard in &mut self.shards {
                shard.wake_on_load_waiters(active.module);
                shard.wake_load_binary_waiters(active.module, false);
            }
        }
        for s in settled {
            s.invoke();
        }
    }

    /// Processes completed `-on_load` hooks, staged `code:load_binary/3` payloads, and lazy
    /// `.beam` autoload requests between turns (`0` locks on the hot turn path).
    pub fn service_code_traps(&mut self) -> bool {
        let (progressed, settled) = self.run_code_pass();
        for s in settled {
            s.invoke();
        }
        progressed
    }

    fn run_code_pass(&mut self) -> (bool, Vec<SettledCodeOpWatch>) {
        if let Some(code) = self.shards.iter().find_map(|shard| shard.halt_status) {
            self.halt_status.get_or_insert(code);
        }
        if self.halt_status.is_some() {
            self.abandon_code_work();
            return (false, Vec::new());
        }

        let mut progressed = false;
        let mut settled: Vec<SettledCodeOpWatch> = Vec::new();

        // 1. Finalize any completed `-on_load` owner processes.
        let mut idx = 0usize;
        while idx < self.active_on_loads.len() {
            let active = self.active_on_loads[idx];
            if self.is_completed_waiter_ready(active.owner) {
                self.active_on_loads.swap_remove(idx);
                let loaded = self
                    .finish_staged_on_load(active.module, active.owner)
                    .is_ok();
                if let Some(answer) = active.answer(&self.code_server, loaded) {
                    settled.extend(answer.record(&self.code_server));
                    for shard in &mut self.shards {
                        shard.wake_load_binary_waiters(active.module, false);
                    }
                }
                progressed = true;
            } else {
                idx += 1;
            }
        }

        // 2. Commit any staged `code:load_binary/3` / `erlang:load_module/2` payloads.
        while let Some(load) = self.code_server.pop_staged_binary_load() {
            progressed = true;
            let (first, receipt, staged) = match load {
                StagedBinaryLoad::Image {
                    module,
                    image,
                    origin,
                    receipt,
                } => {
                    let options = self.code_server.load_options();
                    let decoded = match image {
                        StagedImage::DecodedFrom(module, source) if source.options == options => {
                            Ok(*module)
                        }
                        StagedImage::DecodedFrom(_, ImageSource { bytes, .. })
                        | StagedImage::Bytes(bytes) => {
                            load_beam_module_with(&bytes, &self.atoms, options)
                        }
                    };
                    let staged = match decoded {
                        Ok(image) => self.install_staged(image, origin, receipt),
                        Err(_) => Some(Err(CodeOpOutcome::Refused)),
                    };
                    (module, receipt, staged)
                }
                StagedBinaryLoad::Prepared { code, receipt } => {
                    let Some(first) = code.first() else {
                        continue;
                    };
                    let staged = self.finish_loading(&code, finish_loading_outcome(first));
                    (first.name_atom(), Some(receipt), Some(staged))
                }
            };
            // Otherwise the caller waits for the module's `on_load` function.
            if let Some(staged) = staged
                && let Some(receipt) = receipt
            {
                settled.extend(
                    CodeOpAnswer::of_load(receipt, first, staged).record(&self.code_server),
                );
            }
            for shard in &mut self.shards {
                shard.wake_load_binary_waiters(first, staged.is_none());
            }
        }

        // 2b. Apply staged generation changes in request order, after the loads above.
        while let Some(op) = self.code_server.pop_staged_code_op() {
            progressed = true;
            let answer = match op {
                StagedCodeOp::Purge {
                    module,
                    receipt,
                    step,
                } => self.take_purge_step(module, receipt, step),
                op => {
                    let (answer, settled_on_load) =
                        self.mutate_code_server(|cs| apply_code_op(cs, op));
                    if settled_on_load {
                        for shard in &mut self.shards {
                            shard.wake_on_load_waiters(answer.module);
                        }
                    }
                    answer
                }
            };
            settled.extend(answer.record(&self.code_server));
            for shard in &mut self.shards {
                shard.wake_load_binary_waiters(answer.module, false);
            }
        }

        // 3. Resolve any lazy `.beam` autoload traps and deferred spawns.
        let mut requested_mods: Vec<u32> = Vec::new();
        for shard in &self.shards {
            for &(m, _) in &shard.autoload_waiters {
                if !requested_mods.contains(&m) {
                    requested_mods.push(m);
                }
            }
            for &(m, _) in &shard.deferred_spawns {
                let waiting_on_load = self.code_server.get_active(m).is_none()
                    && self.code_server.has_pending_on_load(m);
                if !waiting_on_load && !requested_mods.contains(&m) {
                    requested_mods.push(m);
                }
            }
        }

        for mod_atom in requested_mods {
            if self.code_server.get_active(mod_atom).is_none()
                && self.code_server.has_pending_on_load(mod_atom)
            {
                for shard in &mut self.shards {
                    if shard.autoload_waiters.iter().any(|&(m, _)| m == mod_atom) {
                        progressed = true;
                        shard.wake_autoload_waiters(mod_atom, true);
                    }
                }
                continue;
            }
            progressed = true;
            if self.code_server.get_active(mod_atom).is_some()
                || !self.code_server.has_autoload_candidate(mod_atom)
            {
                for shard in &mut self.shards {
                    shard.wake_autoload_waiters(mod_atom, false);
                }
                continue;
            }
            let mut moved_to_on_load = false;
            let fetched = AutoloadFetch::new(&self.code_server, &self.atoms, mod_atom);
            if let Some((module, origin)) = fetched.accept(&self.code_server, mod_atom) {
                match self.stage_beam_on_load_with_origin(module, Some(origin)) {
                    Ok(Some(owner_pid)) => {
                        self.track_on_load(mod_atom, owner_pid, OnLoadRequester::Autoload);
                        moved_to_on_load = true;
                    }
                    Ok(None) => {}
                    Err(_) => self.code_server.mark_autoload_failed(mod_atom),
                }
            }
            for shard in &mut self.shards {
                shard.wake_autoload_waiters(mod_atom, moved_to_on_load);
            }
        }

        (progressed, settled)
    }

    /// Makes this thread read the simulated clock while turns run on it, unless
    /// the cluster runs in real time.
    fn enter_sim_clock(&self) -> Option<dreamvm_core_heap::clock::VirtualClockGuard> {
        (!self.dir.is_real_time_clock()).then(|| {
            dreamvm_core_heap::clock::enter_virtual_clock_ns(
                self.virtual_ms.saturating_mul(1_000_000),
            )
        })
    }

    /// The next deadline of a shard's wheel or a directory BIF timer.
    fn earliest_deadline_ms(&self) -> Option<u64> {
        self.shards
            .iter()
            .filter_map(|shard| shard.timer_wheel.earliest_active_deadline())
            .chain(self.dir.earliest_bif_timer_deadline())
            .min()
    }

    /// Runs the simulated multi-scheduler cluster until quiescence (or `max_turns`).
    pub fn run_until_quiescent(&mut self, reduction_budget: u32, max_turns: usize) -> usize {
        self.run_until_quiescent_with(reduction_budget, max_turns, None)
    }

    pub fn run_until_quiescent_with<'a>(
        &mut self,
        reduction_budget: u32,
        max_turns: usize,
        mut custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> usize {
        let mut turns = 0;
        let mut timer_advances = 0usize;
        let mut ready_scheds: Vec<usize> = Vec::with_capacity(self.shards.len());
        let _sim_clock_guard = self.enter_sim_clock();

        while turns < max_turns {
            if self.dir.is_real_time_clock() {
                let now_ms = self.dir.current_clock_ms();
                self.virtual_ms = now_ms;
                let _ = self.dir.advance_bif_timers_to(now_ms);
                for shard in &mut self.shards {
                    shard.advance_timers_to(now_ms);
                }
            } else {
                dreamvm_core_heap::clock::set_virtual_clock_ns(
                    self.virtual_ms.saturating_mul(1_000_000),
                );
            }
            for _ in 0..64 {
                for shard in &mut self.shards {
                    shard.drain_spawns_and_signals();
                }
                let code_progressed = self.service_code_traps();
                if self.halt_status.is_some() {
                    return turns;
                }
                if self
                    .target_actor
                    .is_some_and(|pid| self.has_completed_record(pid))
                {
                    return turns;
                }
                if !code_progressed
                    && !self
                        .shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                {
                    break;
                }
            }

            ready_scheds.clear();
            for (idx, shard) in self.shards.iter().enumerate() {
                if !shard.run_queue.is_empty() {
                    ready_scheds.push(idx);
                }
            }

            if ready_scheds.is_empty() {
                let earliest = self.earliest_deadline_ms();
                if self.dir.is_real_time_clock() {
                    let waiting_target = self
                        .target_actor
                        .is_some_and(|pid| !self.has_completed_record(pid));
                    // A process waiting on a native job resumes when it ends.
                    let native_jobs = self.dir.native_jobs_running.load(Ordering::Relaxed);
                    if !waiting_target
                        && earliest.is_none()
                        && self.active_on_loads.is_empty()
                        && native_jobs == 0
                    {
                        break;
                    }
                    let now_ms = self.dir.current_clock_ms();
                    if let Some(d) = earliest
                        && d <= now_ms
                    {
                        continue;
                    }
                    if spin_for_dirty_waiters(&self.shards, &self.dir, || false) {
                        continue;
                    }
                    let wait_ms = earliest
                        .map(|d| d.saturating_sub(now_ms).clamp(1, 25))
                        .unwrap_or(10);
                    self.dir.shards[0].park(
                        Duration::from_millis(wait_ms),
                        self.dir.statistics.msacc_enabled(),
                    );
                    continue;
                }
                if timer_advances >= max_turns {
                    break;
                }
                let Some(next_ms) = earliest else {
                    break;
                };
                timer_advances += 1;
                let target_ms = next_ms.max(self.virtual_ms);
                self.virtual_ms = target_ms;
                self.wake_epochs_ms.push(target_ms);
                let fired_bif = self.dir.advance_bif_timers_to(target_ms);
                for shard in &mut self.shards {
                    shard.advance_timers_to(target_ms);
                }
                if fired_bif == 0 && self.shards.iter().all(|s| !s.has_work()) {
                    break;
                }
                continue;
            }

            let pick = (self.next_u64() as usize) % ready_scheds.len();
            let sched_idx = ready_scheds[pick];
            let effective_budget = if self.code_server.is_sandbox_trusted() {
                reduction_budget
            } else {
                reduction_budget.clamp(1, 4_000)
            };
            let stepped = self.shards[sched_idx]
                .step_one_turn_with(effective_budget, custom_beam.as_deref_mut());
            if stepped {
                turns += 1;
                if let Some(code) = self.shards[sched_idx].halt_status {
                    self.halt_status = Some(code);
                    break;
                }
            }
        }
        turns
    }

    /// Drives the cluster in real-time daemon mode until `erlang:halt` (`Some(code)`) or
    /// `stop_flag` becomes `true` (`None`), parking cleanly on `shards[0].doorbell` when idle.
    pub fn park_until_halt_or_stop<'a>(
        &mut self,
        reduction_budget: u32,
        stop_flag: &AtomicBool,
        mut custom_beam: Option<&mut CustomBeamFn<'a>>,
    ) -> Option<i32> {
        self.dir.enable_real_time_clock();
        if let Some(origin) = self.dir.real_time_origin() {
            for shard in &mut self.shards {
                shard.timer_wheel.set_origin(origin);
            }
        }
        let mut ready_scheds: Vec<usize> = Vec::with_capacity(self.shards.len());
        while !stop_flag.load(Ordering::Acquire) {
            let now_ms = self.dir.current_clock_ms();
            self.virtual_ms = now_ms;
            let _ = self.dir.advance_bif_timers_to(now_ms);
            for shard in &mut self.shards {
                shard.advance_timers_to(now_ms);
            }
            for _ in 0..64 {
                for shard in &mut self.shards {
                    shard.drain_spawns_and_signals();
                }
                let code_progressed = self.service_code_traps();
                if let Some(code) = self.halt_status {
                    return Some(code);
                }
                if !code_progressed
                    && !self
                        .shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                {
                    break;
                }
            }
            ready_scheds.clear();
            for (idx, shard) in self.shards.iter().enumerate() {
                if !shard.run_queue.is_empty() {
                    ready_scheds.push(idx);
                }
            }
            if !ready_scheds.is_empty() {
                for _ in 0..64 {
                    if stop_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    ready_scheds.clear();
                    for (idx, shard) in self.shards.iter().enumerate() {
                        if !shard.run_queue.is_empty() {
                            ready_scheds.push(idx);
                        }
                    }
                    if ready_scheds.is_empty() {
                        break;
                    }
                    let pick = (self.next_u64() as usize) % ready_scheds.len();
                    let sched_idx = ready_scheds[pick];
                    if self.shards[sched_idx]
                        .step_one_turn_with(reduction_budget, custom_beam.as_deref_mut())
                        && let Some(code) = self.shards[sched_idx].halt_status
                    {
                        self.halt_status = Some(code);
                        return Some(code);
                    }
                    if !self.shards[sched_idx].autoload_waiters.is_empty() {
                        break;
                    }
                }
                continue;
            }
            let earliest = self.earliest_deadline_ms();
            let now_ms = self.dir.current_clock_ms();
            if let Some(d) = earliest
                && d <= now_ms
            {
                continue;
            }
            if spin_for_dirty_waiters(&self.shards, &self.dir, || {
                stop_flag.load(Ordering::Relaxed)
            }) {
                continue;
            }
            let wait_ms = earliest
                .map(|d| d.saturating_sub(now_ms).clamp(1, 25))
                .unwrap_or(25);
            self.dir.shards[0].park(
                Duration::from_millis(wait_ms),
                self.dir.statistics.msacc_enabled(),
            );
        }
        self.halt_status
    }

    /// Executes a single simulated cluster step (advancing virtual timers if needed), returning
    /// `true` iff a turn executed, timers advanced, or a queue entry that was no longer
    /// runnable was dropped while other runnable work remained: `false` means no work is
    /// available. Stepping from inside a running turn on the same thread is unsupported:
    /// the nested turn panics on `TurnScope::open`.
    pub fn step_one_cluster_turn(&mut self, reduction_budget: u32) -> bool {
        let _sim_clock_guard = self.enter_sim_clock();
        loop {
            for shard in &mut self.shards {
                shard.drain_spawns_and_signals();
            }
            if !self
                .shards
                .iter()
                .any(SchedulerShard::has_pending_inbox_work)
            {
                break;
            }
        }
        let mut ready_scheds: Vec<usize> = Vec::with_capacity(self.shards.len());
        for (idx, shard) in self.shards.iter().enumerate() {
            if !shard.run_queue.is_empty() {
                ready_scheds.push(idx);
            }
        }
        if ready_scheds.is_empty() {
            let Some(next_ms) = self.earliest_deadline_ms() else {
                return false;
            };
            let target_ms = next_ms.max(self.virtual_ms);
            self.virtual_ms = target_ms;
            self.wake_epochs_ms.push(target_ms);
            if !self.dir.is_real_time_clock() {
                dreamvm_core_heap::clock::set_virtual_clock_ns(target_ms.saturating_mul(1_000_000));
            }
            let _ = self.dir.advance_bif_timers_to(target_ms);
            for shard in &mut self.shards {
                shard.advance_timers_to(target_ms);
            }
            // A timer whose process is gone wakes nobody, but the next one may.
            return self.shards.iter().any(|s| s.has_work())
                || self.earliest_deadline_ms().is_some();
        }
        let pick = (self.next_u64() as usize) % ready_scheds.len();
        let sched_idx = ready_scheds[pick];
        // A popped entry whose process is no longer runnable (a suspend leaves its queue
        // entry behind) runs nothing, yet it was progress: the queue is shorter.
        self.shards[sched_idx].step_one_turn(reduction_budget)
            || self.shards.iter().any(|s| !s.run_queue.is_empty())
    }

    /// Mutates the shared `CodeServer` between cluster turns without locking during hot turns.
    pub fn mutate_code_server<R>(&mut self, f: impl FnOnce(&mut CodeServer) -> R) -> R {
        let cs_mut = Arc::make_mut(&mut self.code_server);
        let out = f(cs_mut);
        cs_mut.advance_view_version();
        for shard in &mut self.shards {
            shard.code_server = Arc::clone(&self.code_server);
        }
        *self.code_cell.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&self.code_server);
        out
    }

    /// A read-only view of the current `CodeServer`, updated after every change.
    #[must_use]
    pub fn code_server_view(&self) -> CodeServerView {
        CodeServerView(Arc::clone(&self.code_cell))
    }

    /// Stages `mod_in` into `CodeServer`'s `pending` slot without committing `curr -> old`:
    /// - If `mod_in.on_load_entry_pc` is `None`, stages `pending` with `RawWord::nil()` owner and
    ///   returns `Ok((name_atom, None))` for later atomic [`Self::commit_staged_on_load`].
    /// - If `mod_in.on_load_entry_pc` is `Some(epc)`, stages `pending` and spawns `owner_pid` at
    ///   `(pend_id, epc)`, returning `Ok((name_atom, Some(owner_pid)))`.
    pub fn stage_beam_pending(
        &mut self,
        mod_in: CodeModule,
    ) -> Result<(u32, Option<RawWord>), CodeLoadError> {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let name_atom = mod_in.name_atom;
        let Some(epc) = mod_in.on_load_entry_pc else {
            self.mutate_code_server(|cs| {
                cs.stage_on_load(mod_in, RawWord::nil())?;
                Ok(())
            })?;
            return Ok((name_atom, None));
        };

        let owner_pid = self.stage_on_load_owner(mod_in, epc, None)?;
        Ok((name_atom, Some(owner_pid)))
    }

    /// Stages `mod_in` and starts the process that runs its `on_load` function at `epc`.
    fn stage_on_load_owner(
        &mut self,
        mod_in: CodeModule,
        epc: u32,
        origin: Option<LoadOrigin>,
    ) -> Result<RawWord, CodeLoadError> {
        let (sched_id, owner_pid, slot_idx) = self.dir.reserve_pid_round_robin();
        let staged =
            self.mutate_code_server(|cs| cs.stage_on_load_with_origin(mod_in, owner_pid, origin));
        let (pend_id, pend_arc) = match staged {
            Ok(pair) => pair,
            Err(e) => {
                self.dir.release_pid(owner_pid);
                return Err(e);
            }
        };
        // Watched once staged, so only an owner that runs leaves a record.
        self.watch_result(owner_pid);

        let shard = &mut self.shards[sched_id as usize];
        shard.register_active_slot(slot_idx);
        let mut actor = Actor::new_beam(
            owner_pid,
            pend_arc,
            shard.default_young_cap,
            shard.default_old_cap,
        );
        actor
            .exec
            .heap
            .adopt_literals(&self.code_server.global_literals());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = pend_id;
        }
        actor.hot.pc = epc;
        actor.hot.gates |= self.default_gates.load(Ordering::Relaxed);
        shard.slots[slot_idx as usize] = Some(actor);
        shard.run_queue.push_back(slot_idx);
        Ok(owner_pid)
    }

    /// Consumes `owner_pid`'s completion record and verifies that `-on_load` returned `ok`.
    pub fn check_staged_on_load_outcome(
        &mut self,
        owner_pid: RawWord,
    ) -> Result<(), CodeOnLoadFailure> {
        let Some(rec) = self.take_completed_record(owner_pid) else {
            return Err(CodeOnLoadFailure::TimedOut);
        };
        if rec.normal_return.as_ref().and_then(|d| d.as_atom()) == Some(ATOM_OK) {
            Ok(())
        } else if let Some(ret) = rec.normal_return {
            Err(CodeOnLoadFailure::ReturnedNonOk(ret))
        } else {
            Err(CodeOnLoadFailure::Crashed(rec.exit_reason))
        }
    }

    /// Commits a pending module staged by [`Self::stage_beam_pending`] (`curr -> old`,
    /// `pending -> curr`) and wakes any parked first-load waiters.
    pub fn commit_staged_on_load(
        &mut self,
        mod_atom: u32,
    ) -> Result<Arc<CodeModule>, CodeLoadError> {
        let res = self.mutate_code_server(|cs| cs.commit_on_load(mod_atom));
        for shard in &mut self.shards {
            shard.wake_on_load_waiters(mod_atom);
        }
        res
    }

    /// Aborts a pending module staged by [`Self::stage_beam_pending`], reaping `owner_pid` if still
    /// running and leaving any prior `curr`/`old` module generations untouched.
    pub fn abort_staged_on_load(&mut self, mod_atom: u32, owner_pid: Option<RawWord>) {
        if let Some(pid) = owner_pid {
            self.abort_call_actor(pid);
        }
        self.mutate_code_server(|cs| {
            cs.abort_on_load(mod_atom);
        });
        for shard in &mut self.shards {
            shard.wake_on_load_waiters(mod_atom);
        }
    }

    /// Stages a `CodeModule` into `CodeServer`:
    /// - If `module.on_load_entry_pc` is `None`, commits `curr -> old`, `pending -> curr` immediately
    ///   and returns `Ok(None)`.
    /// - If `module.on_load_entry_pc` is `Some(epc)`, installs `pending` (`MODULE_FLAG_ON_LOAD_PENDING`)
    ///   owned by a freshly spawned `owner_pid` executing at `(pend_id, epc)` and returns `Ok(Some(owner_pid))`,
    ///   leaving `curr` active for external callers until `finish_staged_on_load` commits!
    pub fn stage_beam_on_load(
        &mut self,
        mod_in: CodeModule,
    ) -> Result<Option<RawWord>, CodeLoadError> {
        self.stage_beam_on_load_with_origin(mod_in, None)
    }

    fn stage_beam_on_load_with_origin(
        &mut self,
        mod_in: CodeModule,
        origin: Option<LoadOrigin>,
    ) -> Result<Option<RawWord>, CodeLoadError> {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let name_atom = mod_in.name_atom;
        let Some(epc) = mod_in.on_load_entry_pc else {
            self.mutate_code_server(|cs| cs.load_with_origin(mod_in, origin))?;
            for shard in &mut self.shards {
                shard.wake_on_load_waiters(name_atom);
            }
            return Ok(None);
        };
        self.stage_on_load_owner(mod_in, epc, origin).map(Some)
    }

    /// Commits or rolls back a staged `on_load` transaction based on `owner_pid`'s completion
    /// record (`ok` -> `commit_on_load`; non-`ok` or crash -> `abort_on_load`), waking any
    /// parked first-load external callers! Consumes the record. An owner still running is
    /// killed with its image.
    pub fn finish_staged_on_load(
        &mut self,
        mod_atom: u32,
        owner_pid: RawWord,
    ) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
        let record = self.take_completed_record(owner_pid);
        let loaded = record.as_ref().is_some_and(on_load_returned_ok);
        let pending = self.code_server.pending_id_owned_by(mod_atom, owner_pid);
        let current = pending.and_then(|mod_id| {
            self.mutate_code_server(|cs| {
                (cs.finish_on_load(mod_atom, mod_id, loaded) == CodeOpOutcome::Loaded)
                    .then(|| cs.get_active(mod_atom).map(Arc::clone))?
            })
        });
        if record.is_none() {
            self.abort_call_actor(owner_pid);
        }
        let res = on_load_result(record, current);
        for shard in &mut self.shards {
            shard.wake_on_load_waiters(mod_atom);
        }
        res
    }

    /// Loads `mod_in` into the 2-generation `CodeServer`, running any `-on_load(Fun/0)` hook on a
    /// dedicated `Actor` while concurrent cluster actors continue running against prior `curr`
    /// (or park on first load), and committing iff `Fun/0` returns `ok`.
    pub fn load_beam_module(
        &mut self,
        mod_in: CodeModule,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
        self.load_beam_module_with_origin(mod_in, reduction_budget, max_turns, None)
    }

    /// Loads an image with the origin to publish alongside it.
    pub fn load_beam_module_with_origin(
        &mut self,
        mod_in: CodeModule,
        reduction_budget: u32,
        max_turns: usize,
        origin: Option<LoadOrigin>,
    ) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
        let mod_atom = mod_in.name_atom;
        let maybe_owner = self
            .stage_beam_on_load_with_origin(mod_in, origin)
            .map_err(CodeOnLoadFailure::Load)?;
        let Some(owner_pid) = maybe_owner else {
            return Ok(Arc::clone(
                self.code_server
                    .get_active(mod_atom)
                    .expect("active module present after immediate commit"),
            ));
        };
        let mut steps = 0usize;
        while steps < max_turns && !self.has_completed_record(owner_pid) {
            let traps = self.service_code_traps();
            if !self.step_one_cluster_turn(reduction_budget) && !traps {
                break;
            }
            steps += 1;
        }
        self.finish_staged_on_load(mod_atom, owner_pid)
    }

    /// OTP `erlang:check_process_code/2` across all `SimCluster` shards: checks `IP`,
    /// `call_frames`, and `catch_frames` (including parked `caller_frames`).
    pub fn check_process_code(&mut self, pid: RawWord, mod_name: &str, code_gen: CodeGen) -> bool {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let Some((sched_id, slot_idx)) = self.dir.slot_for_pid(pid).map(|slot| slot.route()) else {
            return false;
        };
        let Some(actor) = self
            .shards
            .get(sched_id as usize)
            .and_then(|s| s.slots.get(slot_idx as usize))
            .and_then(|o| o.as_ref())
        else {
            return false;
        };
        if actor.hot.pid != pid {
            return false;
        }
        // A name no atom has names no loaded module.
        let Some(mod_atom) = self.atoms.lookup(mod_name) else {
            return false;
        };
        actor_holds_code_gen(&self.code_server, actor, mod_atom, code_gen)
    }

    /// OTP `erlang:delete_module/1`: moves `curr -> old` (`ExportIC` invalidated via `ModuleEpoch`).
    pub fn delete_module(&mut self, mod_name: &str) -> Result<bool, CodeLoadError> {
        let mod_atom = self.atoms.intern(mod_name);
        self.mutate_code_server(|cs| cs.delete_module(mod_atom))
    }

    /// OTP `code:soft_purge/1`: purges `old` iff zero live actors hold `old_mod_id`.
    pub fn soft_purge(&mut self, mod_name: &str) -> bool {
        let mod_atom = self.atoms.intern(mod_name);
        self.soft_purge_atom(mod_atom)
    }

    /// [`Self::soft_purge`] by atom id.
    pub fn soft_purge_atom(&mut self, mod_atom: u32) -> bool {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let Some(old_id) = self.code_server.old_id_of(mod_atom) else {
            return true;
        };
        if self.shards.iter().any(|shard| shard.holds_mod_id(old_id)) {
            return false;
        }
        self.mutate_code_server(|cs| cs.soft_purge(mod_atom, |_| false))
    }

    /// Installs a queued image. `None` when its `on_load` function has started and its
    /// outcome answers `receipt`.
    fn install_staged(
        &mut self,
        module: CodeModule,
        origin: Option<LoadOrigin>,
        receipt: Option<CodeOpReceiptKey>,
    ) -> Option<Result<LoadedGeneration, CodeOpOutcome>> {
        let name = module.name_atom;
        if self.code_server.load_purges(name, receipt) {
            let _ = self.soft_purge_atom(name);
        }
        match self.stage_beam_on_load_with_origin(module, origin) {
            Ok(Some(owner)) => {
                self.track_on_load(name, owner, OnLoadRequester::Load(receipt));
                None
            }
            Ok(None) => {
                let mod_id = self.code_server.active_id_of(name);
                let mod_id = mod_id.expect("a module loaded without `on_load` is current");
                Some(Ok((mod_id, CodeOpOutcome::Loaded)))
            }
            Err(error) => Some(Err(refused_load_outcome(error))),
        }
    }

    /// `erlang:finish_loading/1` of `code`, which answers `outcome` unless refused.
    fn finish_loading(
        &mut self,
        code: &[Arc<PreparedCode>],
        outcome: CodeOpOutcome,
    ) -> Result<LoadedGeneration, CodeOpOutcome> {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let loaded = self
            .mutate_code_server(|cs| cs.finish_loading(code))
            .map_err(refused_load_outcome)?;
        if outcome == CodeOpOutcome::Loaded {
            for &(name, _) in &loaded {
                for shard in &mut self.shards {
                    shard.wake_on_load_waiters(name);
                }
            }
        }
        Ok((loaded[0].1, outcome))
    }

    /// Takes one step of a purge. Every scheduler is between turns here, so each sees a
    /// closed generation at once.
    fn take_purge_step(
        &mut self,
        module: u32,
        receipt: CodeOpReceiptKey,
        step: PurgeStep,
    ) -> CodeOpAnswer {
        let generation = self.code_server.old_id_of(module);
        let outcome = match (step, generation) {
            (PurgeStep::Abort, _) => {
                if let Some(old_id) = generation {
                    self.mutate_code_server(|cs| cs.abort_purge(old_id));
                }
                CodeOpOutcome::NotPurged
            }
            (_, None) => CodeOpOutcome::NoOldCode,
            (PurgeStep::Prepare, Some(_)) => {
                self.mutate_code_server(|cs| cs.begin_purge(module));
                CodeOpOutcome::PurgePrepared
            }
            (PurgeStep::Soft, _) if self.code_server.purge_prepared() == Some(module) => {
                CodeOpOutcome::NotPurged
            }
            (PurgeStep::Complete | PurgeStep::Soft, Some(old_id)) => {
                if self.soft_purge_atom(module) {
                    CodeOpOutcome::Purged
                } else {
                    self.mutate_code_server(|cs| cs.abort_purge(old_id));
                    CodeOpOutcome::NotPurged
                }
            }
        };
        if step != PurgeStep::Soft {
            self.code_server
                .set_purge_prepared((outcome == CodeOpOutcome::PurgePrepared).then_some(module));
        }
        CodeOpAnswer {
            receipt,
            module,
            generation,
            outcome,
        }
    }

    /// OTP `code:purge/1`: kills all lingering actors holding `old_mod_id` with reason `:killed`,
    /// drops `old` so `OriginAlloc<Code>` frees immediately, and returns `true` iff any lingering
    /// process was killed.
    pub fn purge(&mut self, mod_name: &str) -> bool {
        for shard in &mut self.shards {
            shard.drain_spawns_and_signals();
        }
        let mod_atom = self.atoms.intern(mod_name);
        let Some(old_id) = self.code_server.old_id_of(mod_atom) else {
            return false;
        };
        let killed_atom = self.dir.atom_killed;
        let mut killed_count = 0usize;
        for shard in &mut self.shards {
            let mut to_kill: Vec<u32> = Vec::new();
            for &slot_idx in &shard.active_slot_indices {
                if let Some(Some(actor)) = shard.slots.get(slot_idx as usize)
                    && actor.holds_mod_id(old_id)
                {
                    to_kill.push(slot_idx);
                }
            }
            for slot_idx in to_kill {
                shard.terminate_actor(
                    slot_idx,
                    false,
                    None,
                    None,
                    DetachedTerm::immediate(RawWord::atom(killed_atom)),
                );
                killed_count += 1;
            }
        }
        self.mutate_code_server(|cs| cs.purge(mod_atom, |_| killed_count))
    }
}

#[derive(Clone, Debug)]
pub enum CodeOnLoadFailure {
    Load(CodeLoadError),
    ReturnedNonOk(DetachedTerm),
    Crashed(DetachedTerm),
    TimedOut,
}

fn actor_holds_code_gen(cs: &CodeServer, actor: &Actor, mod_atom: u32, code_gen: CodeGen) -> bool {
    if let ExecutionHome::Beam(beam) = &actor.exec.home
        && cs.check_process_code(
            mod_atom,
            code_gen,
            Some(beam.active_mod_id),
            &beam.call_frames,
            &beam.catch_frames,
        )
    {
        return true;
    }
    if let Some(cold) = actor.exec.cold_suspended.as_ref() {
        for act in &cold.caller_frames {
            if let dreamvm_core_actor::ParkedActivation::Beam(b) = act {
                let active_id = matches!(
                    b.call_site.completion,
                    dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                )
                .then_some(b.beam.active_mod_id);
                if cs.check_process_code(
                    mod_atom,
                    code_gen,
                    active_id,
                    &b.beam.call_frames,
                    &b.beam.catch_frames,
                ) {
                    return true;
                }
            }
        }
    }
    false
}

// ============================================================================
// Multi-Threaded OS Worker Pool (`MultiSchedulerPool`)
// ============================================================================

const NO_HALT_STATUS: i64 = i64::MIN;

struct PoolWorkerHandles {
    shutdown: bool,
    handles: Vec<JoinHandle<()>>,
}

struct PoolWorkerSpawner {
    count: usize,
    reduction_budget: u32,
    dir: Arc<PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    flight_ring: Arc<FlightRing>,
    default_gates: Arc<AtomicU32>,
    code: Arc<CodeCoordinator>,
    beam_factory: Arc<RwLock<Option<CustomBeamFactory>>>,
    factory_version: Arc<AtomicU64>,
    halt_status: Arc<AtomicI64>,
    done_pair: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    results: SharedCompletedRecords,
    initial_shards: Vec<Mutex<Option<SchedulerShard>>>,
    state: Mutex<PoolWorkerHandles>,
}

impl PoolWorkerSpawner {
    fn spawn_worker(&self, i: usize) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown || !self.dir.shards[i].mark_worker_started() {
            return;
        }
        let prebuilt_shard = self
            .initial_shards
            .get(i)
            .and_then(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        let count = self.count;
        let reduction_budget = self.reduction_budget;
        let dir_c = Arc::clone(&self.dir);
        // Pairs with `PurgeBarrier::arm`: a purge that does not see this worker started
        // closed its generation in the view read here.
        core::sync::atomic::fence(Ordering::SeqCst);
        let init_cs = self.code.latest();
        let coord_c = Arc::clone(&self.code);
        let factory_c = Arc::clone(&self.beam_factory);
        let factory_ver_c = Arc::clone(&self.factory_version);
        let halt_c = Arc::clone(&self.halt_status);
        let done_c = Arc::clone(&self.done_pair);
        let atoms_c = Arc::clone(&self.atoms);
        let ring_c = Arc::clone(&self.flight_ring);
        let gates_c = Arc::clone(&self.default_gates);
        let shutdown_c = Arc::clone(&self.shutdown);
        let results_c = Arc::clone(&self.results);
        let handle = thread::Builder::new()
            .name(format!("dream-sched-{i}"))
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                let mut shard = prebuilt_shard.unwrap_or_else(|| {
                    SchedulerShard::with_observability(
                        i as u16,
                        dir_c.current_clock_ms(),
                        Arc::clone(&dir_c),
                        init_cs,
                        Arc::clone(&atoms_c),
                        ring_c,
                        gates_c,
                        Some(Arc::clone(&results_c)),
                    )
                });
                shard.done_pair = Some(Arc::clone(&done_c));
                shard.code_publication = Some(CodePublication {
                    coord: Arc::clone(&coord_c),
                    seen: 0,
                });
                let _ = CODE_COORDINATOR.with(|active| active.set(Arc::downgrade(&coord_c)));
                dreamvm_core_actor::kernel::scheduler_thread::enter(i as u32 + 1);
                let mut local_factory_ver = 0u64;
                let mut local_subs_epoch = 0u64;
                // The hooks whose start this thread ran, so replacement, removal and
                // thread exit stop that owner and no other.
                let mut started_hooks: Option<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>> =
                    None;
                let mut local_runner: Option<CustomBeamRunner> = None;
                let mut code_ev_buf: Vec<CodeEvent> = Vec::with_capacity(8);

                while !shutdown_c.load(Ordering::Acquire) {
                    if halt_c.load(Ordering::Acquire) != NO_HALT_STATUS {
                        dir_c.shards[i].park(Duration::from_millis(25), false);
                        continue;
                    }
                    let se = dir_c.subsystems_epoch();
                    if se != local_subs_epoch {
                        if let Some(previous) = started_hooks.take() {
                            previous.on_scheduler_thread_stop(i as u16);
                        }
                        started_hooks = dir_c.subsystems();
                        if let Some(subs) = &started_hooks {
                            subs.on_scheduler_thread_start(i as u16);
                        }
                        local_subs_epoch = se;
                    }

                    let fv = factory_ver_c.load(Ordering::Acquire);
                    if fv != local_factory_ver {
                        local_runner = factory_c
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                            .map(|f| f());
                        local_factory_ver = fv;
                    }

                    shard.refresh_code_view();

                    if dir_c.shards[i].has_pending_code_events() {
                        shard.refresh_code_view();
                        code_ev_buf.clear();
                        dir_c.shards[i].drain_code_events(&mut code_ev_buf);
                        for event in &code_ev_buf {
                            let (mod_atom, moved) = (event.mod_atom, event.moved_to_on_load);
                            match event.kind {
                                CodeEventKind::Autoload => {
                                    shard.wake_autoload_waiters(mod_atom, moved);
                                }
                                CodeEventKind::CodeOp => {
                                    shard.wake_load_binary_waiters(mod_atom, moved);
                                }
                                CodeEventKind::OnLoad => shard.wake_on_load_waiters(mod_atom),
                            }
                        }
                    }

                    coord_c.barrier.acknowledge(&mut shard);

                    if shard.code_server.resources.pending_count() > 0 {
                        drain_resource_finalizers(&dir_c, &shard.code_server.resources);
                    }

                    let next_bif = dir_c.next_bif_timer_deadline_ms();
                    let next_local = shard.timer_wheel.next_deadline_hint_ms;
                    if next_bif != u64::MAX || next_local != u64::MAX {
                        let now_ms = dir_c.current_clock_ms();
                        if next_bif <= now_ms {
                            let _ = dir_c.advance_bif_timers_to(now_ms);
                        }
                        if next_local <= now_ms {
                            shard.advance_timers_to(now_ms);
                        }
                    }

                    let stepped = shard.step_one_turn_with(
                        reduction_budget,
                        local_runner
                            .as_deref_mut()
                            .map(|r| r as &mut CustomBeamFn<'_>),
                    );

                    if let Some(code) = shard.halt_status {
                        // Consume the shard's status before a caller can clear the pool flag.
                        shard.halt_status = None;
                        coord_c.halt(code);
                        for s in &dir_c.shards {
                            s.doorbell.notify();
                        }
                        let _g = done_c.0.lock().unwrap_or_else(|e| e.into_inner());
                        done_c.1.notify_all();
                        continue;
                    }

                    let needs_code_service = !shard.autoload_waiters.is_empty()
                        || shard.deferred_spawns.iter().any(|&(m, _)| {
                            !(shard.code_server.get_active(m).is_none()
                                && shard.code_server.has_pending_on_load(m))
                        })
                        || shard.code_server.has_staged_binary_loads()
                        || shard.code_server.has_staged_code_ops()
                        || coord_c.has_on_loads.load(Ordering::Acquire)
                        || coord_c.barrier.ready.load(Ordering::Acquire);

                    if needs_code_service {
                        pool_service_code_traps(&mut shard, &coord_c);
                    }

                    if stepped || shard.has_work() {
                        continue;
                    }

                    if count > 1 && !dir_c.statistics.msacc_enabled() {
                        let mut woke_on_spin = false;
                        for _ in 0..32 {
                            core::hint::spin_loop();
                            if shard.has_work()
                                || dir_c.shards[i].has_pending_code_events()
                                || shutdown_c.load(Ordering::Relaxed)
                            {
                                woke_on_spin = true;
                                break;
                            }
                        }
                        if woke_on_spin {
                            continue;
                        }
                    }

                    // A local process parked on a dirty job usually resumes
                    // within microseconds; only shards with a parked dirty
                    // waiter spin before sleeping.
                    if spin_for_dirty_waiters(core::slice::from_ref(&shard), &dir_c, || {
                        shutdown_c.load(Ordering::Relaxed)
                    }) {
                        continue;
                    }

                    if shard.code_server.resources.pending_count() > 0 {
                        drain_resource_finalizers(&dir_c, &shard.code_server.resources);
                    }

                    let wheel_min = shard.timer_wheel.earliest_active_deadline();
                    dir_c.shards[i].set_timer_wheel_deadline_hint(wheel_min.unwrap_or(u64::MAX));
                    let earliest = match (wheel_min, dir_c.earliest_bif_timer_deadline()) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    let wait_ms = if let Some(d) = earliest {
                        let now_ms = dir_c.current_clock_ms();
                        if d <= now_ms {
                            continue;
                        }
                        d.saturating_sub(now_ms).clamp(1, 25)
                    } else {
                        25
                    };
                    dir_c.shards[i].park(
                        Duration::from_millis(wait_ms),
                        dir_c.statistics.msacc_enabled(),
                    );
                }
                let shutdown_det =
                    DetachedTerm::immediate(RawWord::atom(atoms_c.intern("shutdown")));
                for idx in 0..shard.slots.len() {
                    if let Some(actor) = shard.slots.get_mut(idx).and_then(Option::take) {
                        if let Some(subs) = dir_c.subsystems() {
                            subs.on_exit_owner_resources(actor.hot.pid, &shutdown_det);
                        }
                        let origin_slot = dir_c
                            .slot_for_pid(actor.hot.pid)
                            .map_or(0, |s| s.native_origin_slot());
                        crate::polyglot::drop_contained(origin_slot, actor);
                    }
                }
                shard.slots.clear();
                if let Some(subs) = started_hooks.take() {
                    subs.on_scheduler_thread_stop(i as u16);
                }
            })
            .expect("spawn scheduler OS thread");
        guard.handles.push(handle);
    }
}

/// How many times an idle scheduler polls for work while a local actor is
/// parked on a dirty job before it sleeps (tens of microseconds).
const NATIVE_JOB_IDLE_POLLS: u32 = 4_096;

/// Bounded idle poll shared by `+S 1` (`SimCluster`) and `+S N`
/// (`MultiSchedulerPool`): spins only when at least one shard in `shards`
/// owns a local actor parked on `AwaitDirty` (`dirty_waiters() > 0`).
#[inline]
fn spin_for_dirty_waiters(
    shards: &[SchedulerShard],
    dir: &PidSlotDirectory,
    stop: impl Fn() -> bool,
) -> bool {
    if !shards
        .iter()
        .any(|s| dir.shards[s.sched_id as usize].dirty_waiters() > 0)
    {
        return false;
    }
    for _ in 0..NATIVE_JOB_IDLE_POLLS {
        core::hint::spin_loop();
        if shards.iter().any(SchedulerShard::has_work) || stop() {
            return true;
        }
    }
    false
}

/// Production multi-scheduler runtime spawning `dream-sched-0` eagerly and secondary
/// `dream-sched-1..N` OS worker threads lazily on first work routed to each shard.
pub struct MultiSchedulerPool {
    pub code_server: Arc<CodeServer>,
    pub atoms: Arc<AtomTable>,
    pub dir: Arc<PidSlotDirectory>,
    pub flight_ring: Arc<FlightRing>,
    pub default_gates: Arc<AtomicU32>,
    code: Arc<CodeCoordinator>,
    beam_factory: Arc<RwLock<Option<CustomBeamFactory>>>,
    factory_version: Arc<AtomicU64>,
    halt_status: Arc<AtomicI64>,
    done_pair: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    results: SharedCompletedRecords,
    worker_spawner: Arc<PoolWorkerSpawner>,
}

impl MultiSchedulerPool {
    pub fn new(
        num_schedulers: usize,
        code_server: Arc<CodeServer>,
        atoms: Arc<AtomTable>,
        reduction_budget: u32,
    ) -> Self {
        atoms.attach_fun_table(Arc::clone(&code_server.fun_identities));
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let atom_local_node = atoms.intern("nonode@nohost");
        let dir = PidSlotDirectory::new(num_schedulers, atom_kill, atom_killed, atom_noproc);
        dir.set_local_node_atom(atom_local_node);
        dir.set_per_shard_threads(true);
        dir.enable_real_time_clock();
        let count = dir.num_schedulers();
        let flight_ring = Arc::new(FlightRing::with_capacity_pow2(1024));
        let default_gates = Arc::new(AtomicU32::new(0));
        let latest_cs = Arc::new(RwLock::new(Arc::clone(&code_server)));
        install_spawn_heap_resolver(&dir, &latest_cs);
        let beam_factory: Arc<RwLock<Option<CustomBeamFactory>>> = Arc::new(RwLock::new(None));
        let factory_version = Arc::new(AtomicU64::new(0));
        let halt_status = Arc::new(AtomicI64::new(NO_HALT_STATUS));
        let done_pair = Arc::new((Mutex::new(()), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let results: SharedCompletedRecords = Arc::default();
        let code = Arc::new(CodeCoordinator::new(
            latest_cs,
            &dir,
            &atoms,
            &results,
            &done_pair,
            &halt_status,
            &shutdown,
            Vec::new(),
        ));

        let worker_spawner = Arc::new(PoolWorkerSpawner {
            count,
            reduction_budget,
            dir: Arc::clone(&dir),
            atoms: Arc::clone(&atoms),
            flight_ring: Arc::clone(&flight_ring),
            default_gates: Arc::clone(&default_gates),
            code: Arc::clone(&code),
            beam_factory: Arc::clone(&beam_factory),
            factory_version: Arc::clone(&factory_version),
            halt_status: Arc::clone(&halt_status),
            done_pair: Arc::clone(&done_pair),
            shutdown: Arc::clone(&shutdown),
            results: Arc::clone(&results),
            initial_shards: Vec::new(),
            state: Mutex::new(PoolWorkerHandles {
                shutdown: false,
                handles: Vec::with_capacity(count.min(4)),
            }),
        });

        let spawner_cb: Arc<dyn Fn(u16) + Send + Sync> = {
            let weak_ws = Arc::downgrade(&worker_spawner);
            Arc::new(move |sched_id: u16| {
                if let Some(ws) = weak_ws.upgrade()
                    && (sched_id as usize) < ws.count
                {
                    ws.spawn_worker(sched_id as usize);
                }
            })
        };
        for shard_dir in &dir.shards {
            shard_dir.set_lazy_spawner(Arc::clone(&spawner_cb));
        }
        worker_spawner.spawn_worker(0);

        Self {
            code_server,
            atoms,
            dir,
            flight_ring,
            default_gates,
            code,
            beam_factory,
            factory_version,
            halt_status,
            done_pair,
            shutdown,
            results,
            worker_spawner,
        }
    }

    /// Promotes a pre-populated [`SimCluster`] (e.g. after `restore_snapshot_actors`) into
    /// a multi-threaded [`MultiSchedulerPool`] preserving every restored shard, actor, timer,
    /// and directory registration in place.
    pub fn from_sim_cluster(sim: SimCluster, reduction_budget: u32) -> Self {
        let SimCluster {
            code_server,
            atoms,
            dir,
            flight_ring,
            default_gates,
            shards,
            results,
            active_on_loads,
            code_cell: latest_cs,
            ..
        } = sim;
        atoms.attach_fun_table(Arc::clone(&code_server.fun_identities));
        dir.set_per_shard_threads(true);
        dir.enable_real_time_clock();
        let count = dir.num_schedulers();
        let beam_factory: Arc<RwLock<Option<CustomBeamFactory>>> = Arc::new(RwLock::new(None));
        let factory_version = Arc::new(AtomicU64::new(0));
        let halt_status = Arc::new(AtomicI64::new(NO_HALT_STATUS));
        let done_pair = Arc::new((Mutex::new(()), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let code = Arc::new(CodeCoordinator::new(
            latest_cs,
            &dir,
            &atoms,
            &results,
            &done_pair,
            &halt_status,
            &shutdown,
            active_on_loads,
        ));

        let mut initial_shards = Vec::with_capacity(shards.len());
        let mut eager_workers = Vec::new();
        let origin = dir.real_time_origin();
        for (idx, mut shard) in shards.into_iter().enumerate() {
            if idx == 0 || !shard.active_slot_indices.is_empty() || shard.has_work() {
                eager_workers.push(idx);
            }
            // A worker advances its wheel only once a timer is due, so the wheel
            // reads the real clock before its first timer is armed.
            if let Some(origin) = origin {
                shard.timer_wheel.set_origin(origin);
            }
            shard.results = Some(Arc::clone(&results));
            shard.done_pair = Some(Arc::clone(&done_pair));
            initial_shards.push(Mutex::new(Some(shard)));
        }

        let worker_spawner = Arc::new(PoolWorkerSpawner {
            count,
            reduction_budget,
            dir: Arc::clone(&dir),
            atoms: Arc::clone(&atoms),
            flight_ring: Arc::clone(&flight_ring),
            default_gates: Arc::clone(&default_gates),
            code: Arc::clone(&code),
            beam_factory: Arc::clone(&beam_factory),
            factory_version: Arc::clone(&factory_version),
            halt_status: Arc::clone(&halt_status),
            done_pair: Arc::clone(&done_pair),
            shutdown: Arc::clone(&shutdown),
            results: Arc::clone(&results),
            initial_shards,
            state: Mutex::new(PoolWorkerHandles {
                shutdown: false,
                handles: Vec::with_capacity(count.min(4)),
            }),
        });

        let spawner_cb: Arc<dyn Fn(u16) + Send + Sync> = {
            let weak_ws = Arc::downgrade(&worker_spawner);
            Arc::new(move |sched_id: u16| {
                if let Some(ws) = weak_ws.upgrade()
                    && (sched_id as usize) < ws.count
                {
                    ws.spawn_worker(sched_id as usize);
                }
            })
        };
        for shard_dir in &dir.shards {
            shard_dir.set_lazy_spawner(Arc::clone(&spawner_cb));
        }
        for idx in eager_workers {
            worker_spawner.spawn_worker(idx);
        }

        Self {
            code_server,
            atoms,
            dir,
            flight_ring,
            default_gates,
            code,
            beam_factory,
            factory_version,
            halt_status,
            done_pair,
            shutdown,
            results,
            worker_spawner,
        }
    }

    /// Installs or clears the per-worker custom BEAM runner factory (e.g. `SharedJitEngine`).
    pub fn set_custom_beam_factory(&self, factory: Option<CustomBeamFactory>) {
        *self.beam_factory.write().unwrap_or_else(|e| e.into_inner()) = factory;
        self.factory_version.fetch_add(1, Ordering::AcqRel);
        for shard in &self.dir.shards {
            shard.doorbell.notify();
        }
    }

    /// Returns a snapshot of the most recently published `CodeServer`.
    pub fn latest_code_server(&self) -> Arc<CodeServer> {
        self.code.latest()
    }

    /// A read-only view of the current `CodeServer`, updated after every change.
    #[must_use]
    pub fn code_server_view(&self) -> CodeServerView {
        CodeServerView(Arc::clone(&self.code.latest))
    }

    /// Mutates the shared `CodeServer` snapshot and publishes the new version to all workers.
    pub fn mutate_code_server<R>(&self, f: impl FnOnce(&mut CodeServer) -> R) -> R {
        let _state = self.code.lock();
        let mut working = self.code.latest();
        let out = f(Arc::make_mut(&mut working));
        self.code.publish(&mut working);
        for shard in &self.dir.shards {
            shard.doorbell.notify();
        }
        out
    }

    #[inline]
    pub fn halt_status(&self) -> Option<i32> {
        let raw = self.halt_status.load(Ordering::Acquire);
        (raw != NO_HALT_STATUS).then_some(raw as i32)
    }

    /// Clear the last halt so workers can process another run.
    pub fn clear_halt_status(&self) {
        // A halt under way finishes its cleanup first.
        let state = self.code.lock();
        self.halt_status.store(NO_HALT_STATUS, Ordering::Release);
        if !self.code.is_stopped() {
            self.code.latest().resume_code_op_watches();
        }
        drop(state);
    }

    /// Blocks the caller (without busy-spinning) until `pid` finishes, `erlang:halt` fires, or
    /// `timeout` elapses. Returns `true` if `pid` finished or `halt_status` became `Some`.
    pub fn wait_for_target_or_halt(&self, pid: RawWord, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut guard = self.done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.halt_status().is_some() || self.is_completed_waiter_ready(pid) {
                return true;
            }
            let wait = if let Some(deadline) = deadline {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                (deadline - now).min(Duration::from_millis(20))
            } else {
                Duration::from_millis(20)
            };
            let (g, _) = self
                .done_pair
                .1
                .wait_timeout(guard, wait)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }

    /// Parks the caller in daemon mode until `erlang:halt` (`Some(code)`) or `stop_flag` (`None`).
    pub fn park_until_halt_or_stop(&self, stop_flag: &AtomicBool) -> Option<i32> {
        let mut guard = self.done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(code) = self.halt_status() {
                return Some(code);
            }
            if stop_flag.load(Ordering::Acquire) {
                return self.halt_status();
            }
            let (g, _) = self
                .done_pair
                .1
                .wait_timeout(guard, Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }

    /// Loads `mod_in` into the pool's 2-generation `CodeServer`, running any `-on_load` hook on
    /// one of the worker OS threads and committing iff it returns `ok`.
    ///
    /// Old code in the way is purged first. When a process still uses it, the load fails
    /// with [`CodeLoadError::NotPurged`].
    pub fn load_beam_module(
        &self,
        mod_in: CodeModule,
        timeout: Duration,
    ) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
        self.load_beam_module_with_origin(mod_in, timeout, None)
    }

    /// Loads an image with the origin to publish alongside it.
    pub fn load_beam_module_with_origin(
        &self,
        mod_in: CodeModule,
        timeout: Duration,
        origin: Option<LoadOrigin>,
    ) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
        let mod_atom = mod_in.name_atom;
        if self.code.latest().needs_purge(mod_atom) {
            self.soft_purge(mod_atom, timeout)?;
        }

        let mut state = self.code.lock();
        let mut pass = CodePass::new(&self.code);
        let Some(epc) = mod_in.on_load_entry_pc else {
            let loaded = pass
                .working_mut()
                .load_with_origin(mod_in, origin)
                .map_err(CodeOnLoadFailure::Load)?;
            pass.events
                .push(on_load_event(mod_atom, Some(loaded), None));
            let current = pass.working.get_active(mod_atom).map(Arc::clone);
            pass.publish(&self.code, &state);
            return current.ok_or(CodeOnLoadFailure::Load(CodeLoadError::NoPendingOnLoad));
        };
        if self.code.is_stopped() {
            return Err(CodeOnLoadFailure::TimedOut);
        }
        let (mod_id, owner) = pass
            .stage_owner(&self.code, 0, mod_in, epc, origin)
            .map_err(CodeOnLoadFailure::Load)?;
        state.on_loads.push(ActiveOnLoad {
            module: mod_atom,
            mod_id,
            owner,
            requester: OnLoadRequester::Direct,
        });
        pass.publish(&self.code, &state);
        drop(state);

        let _ = self.wait_for_target_or_halt(owner, timeout);

        state = self.code.lock();
        let Some(pos) = state.on_loads.iter().position(|a| a.owner == owner) else {
            // The VM stopped, which discarded the image and its owner.
            return Err(CodeOnLoadFailure::TimedOut);
        };
        state.on_loads.swap_remove(pos);
        let record = self.code.take_finished(owner);
        let mut pass = CodePass::new(&self.code);
        let loaded = record.as_ref().is_some_and(on_load_returned_ok);
        let current = (pass.working_mut().finish_on_load(mod_atom, mod_id, loaded)
            == CodeOpOutcome::Loaded)
            .then(|| pass.working.get_active(mod_atom).map(Arc::clone))
            .flatten();
        pass.events
            .push(on_load_event(mod_atom, Some(mod_id), Some(owner)));
        pass.publish(&self.code, &state);
        drop(state);
        if record.is_none() {
            self.code.kill_owner(owner);
        }
        on_load_result(record, current)
    }

    /// Removes `module`'s old code unless a process uses it, waiting until every worker
    /// has looked.
    fn soft_purge(&self, module: u32, timeout: Duration) -> Result<(), CodeOnLoadFailure> {
        let code = self.code.latest();
        let receipt = CodeOpReceiptKey {
            caller: CodeOpReceiptKey::RUST_CALLER,
            op_id: code.alloc_code_op_id(),
            kind: CodeOpKind::Purge,
        };
        code.enqueue_code_op(StagedCodeOp::Purge {
            module,
            receipt,
            step: PurgeStep::Soft,
        });
        self.dir.shards[0].doorbell.notify();
        let guard = self.done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.done_pair.1.wait_timeout_while(guard, timeout, |()| {
            self.halt_status().is_none() && code.peek_code_op_outcome(receipt).is_none()
        });
        let result = code.take_code_op_outcome(receipt);
        code.discard_code_op_outcome(receipt);
        match result.map(|result| result.outcome) {
            None => Err(CodeOnLoadFailure::TimedOut),
            Some(CodeOpOutcome::NotPurged) => {
                Err(CodeOnLoadFailure::Load(CodeLoadError::NotPurged))
            }
            Some(_) => Ok(()),
        }
    }

    pub fn set_default_gates(&self, gates: u32) {
        self.default_gates.store(gates, Ordering::Release);
    }

    /// Installs a host-enforced [`dreamvm_core_bif::SandboxPolicy`] on the pool's `CodeServer`
    /// and notifies all worker shards.
    pub fn set_sandbox_policy(&self, policy: dreamvm_core_bif::SandboxPolicy) {
        self.mutate_code_server(|cs| cs.set_sandbox_policy_mut(policy));
    }

    /// Installs a monotonic [`dreamvm_core_bif::SandboxSurface`] on the pool's `CodeServer`.
    pub fn set_sandbox_surface(&self, surface: dreamvm_core_bif::SandboxSurface) {
        self.mutate_code_server(|cs| cs.set_sandbox_surface_mut(surface));
    }

    /// Returns the pool's active [`dreamvm_core_bif::SandboxPolicy`].
    #[must_use]
    pub fn sandbox_policy(&self) -> dreamvm_core_bif::SandboxPolicy {
        self.latest_code_server().sandbox_policy()
    }

    /// Validates `preemption` against the pool's active [`dreamvm_core_bif::SandboxPolicy`]
    /// and fuel setting.
    pub fn validate_fuel_and_preemption(
        &self,
        preemption: dreamvm_core_actor::SlicePreemptionPolicy,
        has_fuel: bool,
    ) -> Result<(), dreamvm_core_bif::SandboxPolicyError> {
        self.latest_code_server()
            .sandbox_policy()
            .validate_preemption(
                preemption == dreamvm_core_actor::SlicePreemptionPolicy::Cooperative,
                has_fuel,
            )
    }

    pub fn spawn_beam_mfa(&self, mod_name: &str, fun_name: &str, args: &[DetachedTerm]) -> RawWord {
        self.spawn_beam_mfa_with(mod_name, fun_name, args, SpawnMemOpts::default())
    }

    /// [`Self::spawn_beam_mfa`] for a host call that must respect the process limit:
    /// `Err(SpawnRefusal::ProcessLimit)` at `+P`, with no process created.
    pub fn try_spawn_beam_mfa(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
    ) -> Result<RawWord, SpawnRefusal> {
        let reserved = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        Ok(self.enqueue_beam_mfa(reserved, mod_name, fun_name, args, SpawnMemOpts::default()))
    }

    /// Spawns one of the system processes boot starts (`erl_system_process_otp`),
    /// which `erts_internal:is_system_process/1` reports, at `priority`.
    pub fn spawn_system_beam_mfa(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        priority: dreamvm_core_actor::ProcessPriority,
    ) -> RawWord {
        let mem_opts = SpawnMemOpts {
            system: true,
            priority,
            ..SpawnMemOpts::default()
        };
        self.spawn_beam_mfa_with(mod_name, fun_name, args, mem_opts)
    }

    fn spawn_beam_mfa_with(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        mem_opts: SpawnMemOpts,
    ) -> RawWord {
        let reserved = if mem_opts.system {
            self.dir.reserve_pid_local_or_round_robin(0)
        } else {
            self.dir.reserve_pid_round_robin()
        };
        self.enqueue_beam_mfa(reserved, mod_name, fun_name, args, mem_opts)
    }

    fn enqueue_beam_mfa(
        &self,
        (sched_id, pid, slot_idx): (u16, RawWord, u32),
        mod_name: &str,
        fun_name: &str,
        args: &[DetachedTerm],
        mem_opts: SpawnMemOpts,
    ) -> RawWord {
        let mod_atom = self.atoms.intern(mod_name);
        let fun_atom = self.atoms.intern(fun_name);
        if let (Ok(arity), Some(slot)) = (u8::try_from(args.len()), self.dir.slot_for_pid(pid)) {
            slot.set_initial_call(mod_atom, fun_atom, arity);
        }
        self.watch_result(pid);
        let det_args = detached_list(args, &self.code_server);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::BeamMfa {
                mod_atom,
                fun_atom,
                args: det_args,
                arity: args.len(),
            },
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 0,
            mem_opts,
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_rust_async(&self, body: Box<dyn AsyncActorBody>) -> RawWord {
        let reserved = self.dir.reserve_pid_round_robin();
        self.enqueue_rust_async(reserved, body)
    }

    /// [`Self::spawn_rust_async`] for a host call that must respect the process limit.
    pub fn try_spawn_rust_async(
        &self,
        body: Box<dyn AsyncActorBody>,
    ) -> Result<RawWord, SpawnRefusal> {
        let reserved = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        Ok(self.enqueue_rust_async(reserved, body))
    }

    fn enqueue_rust_async(
        &self,
        (sched_id, pid, slot_idx): (u16, RawWord, u32),
        body: Box<dyn AsyncActorBody>,
    ) -> RawWord {
        self.watch_result(pid);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustHome(body),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        pid
    }

    pub fn spawn_async_future<F, Fut>(&self, factory: F) -> Result<RawWord, SpawnRefusal>
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        self.watch_result(pid);
        let fh = Box::new(AsyncFutureHome::new(pid, Arc::clone(&self.dir), factory));
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFuture(fh),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        Ok(pid)
    }

    pub fn spawn_service<S: TypedGenServer>(&self, state: S) -> Result<RawWord, SpawnRefusal> {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        self.watch_result(pid);
        let svc: Box<dyn ServiceHomeObj> = ServiceHome::boxed(state);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustService(svc),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        Ok(pid)
    }

    pub fn spawn_fiber<C: FiberCoroutine>(&self, coro: C) -> Result<RawWord, SpawnRefusal> {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        self.watch_result(pid);
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFiber(Box::new(coro)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        Ok(pid)
    }

    /// Spawns a dedicated off-scheduler OS thread (`ThreadHome`) bounded by `tier_pool`.
    /// The `ThreadPermit` is released strictly AFTER `DrainThreadIdle` completes!
    pub fn spawn_thread<F>(
        &self,
        tier_pool: &Arc<ThreadTierPool>,
        acquire_timeout: Duration,
        f: F,
    ) -> Result<(RawWord, JoinHandle<()>, Arc<ThreadBridge>), SpawnRefusal>
    where
        F: FnOnce(&mut ThreadCtx) -> Result<DetachedTerm, DetachedTerm> + Send + 'static,
    {
        // OTP checks the process limit before any other spawn resource.
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        let Some(mut permit) = tier_pool.acquire_timeout(acquire_timeout) else {
            self.dir.release_pid(pid);
            return Err(SpawnRefusal::ThreadPoolExhausted);
        };
        // The exit record only watches a published actor: a refused spawn
        // never exits, so its pid rolls back without a stale watch entry.
        self.watch_result(pid);
        let bridge = Arc::new(ThreadBridge::new());
        let act_id = bridge.activation_id;
        let dir_wake = Arc::clone(&self.dir);
        let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = dir_wake.send_signal(
                pid,
                SignalEnvelope::WakeActivation {
                    activation_id: act_id,
                },
            );
        });

        let handle = Box::new(ThreadHomeHandle::new(Arc::clone(&bridge)));
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustThread(handle),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 128,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });

        let bridge_thread = Arc::clone(&bridge);
        let dir_done = Arc::clone(&self.dir);
        let join = thread::Builder::new()
            .name(format!("dream-thread-home-{}", pid.0))
            .spawn(move || {
                let mut tctx = ThreadCtx::new(pid, Arc::clone(&bridge_thread), wake_fn);
                let res = f(&mut tctx);
                // Drop local `RegionOwner` BEFORE `DrainThreadIdle` releases the pool permit!
                drop(tctx);
                let final_eff = match res {
                    Ok(v) => ThreadOutboundEffect::FinishedOk(v),
                    Err(reason) => ThreadOutboundEffect::FinishedExit(reason),
                };
                // Push final completion effect & complete `DrainThreadIdle` BEFORE releasing permit!
                bridge_thread.push_from_thread(final_eff);
                bridge_thread
                    .drain_idle_completed
                    .store(true, Ordering::Release);
                permit.release_on_drain_idle();
                let _ = dir_done.send_signal(
                    pid,
                    SignalEnvelope::WakeActivation {
                        activation_id: act_id,
                    },
                );
            })
            .expect("spawn ThreadHome OS thread");

        Ok((pid, join, bridge))
    }

    /// Spawns an external async home and returns its pid and the handle the
    /// caller polls its body through (see [`AsyncFutureHome::external`]).
    pub fn spawn_external(&self) -> (RawWord, AsyncHandle) {
        let (sched_id, pid, slot_idx) = self.dir.reserve_pid_round_robin();
        self.watch_result(pid);
        let (home, handle) = AsyncFutureHome::external(pid, Arc::clone(&self.dir));
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFuture(Box::new(home)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 128,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        });
        (pid, handle)
    }

    pub fn send_external(&self, target_pid: RawWord, payload: DetachedTerm) -> bool {
        self.dir.send_signal(
            target_pid,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        )
    }

    pub fn exit_external(&self, target_pid: RawWord, reason: DetachedTerm) -> bool {
        let direct_kill = reason.as_atom() == Some(self.dir.atom_kill);
        self.dir.send_signal(
            target_pid,
            SignalEnvelope::Exit {
                from: RawWord::nil(),
                reason,
                linked: false,
                direct_kill,
                seq_token: None,
            },
        )
    }

    /// The exit record of a host-spawned process, once it has exited.
    pub fn completed_record(&self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(pid)
            .cloned()
    }

    /// Whether a host-spawned process has exited and left its record.
    #[must_use]
    pub fn has_completed_record(&self, pid: RawWord) -> bool {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(pid)
            .is_some()
    }

    /// Whether a host-spawned process has exited, left its record, and finished its
    /// post-exit subsystem hooks so external waiters may wake safely.
    #[must_use]
    pub fn is_completed_waiter_ready(&self, pid: RawWord) -> bool {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_waiter_ready(pid)
    }

    /// Removes and returns the exit record of a host-spawned process.
    pub fn take_completed_record(&self, pid: RawWord) -> Option<CompletedActorRecord> {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(pid)
    }

    /// Stops watching `pid` and discards any recorded exit record. The record is
    /// dropped after the lock is released: dropping its terms can run a resource
    /// destructor that reads these records.
    pub fn discard_completed_record(&self, pid: RawWord) {
        let removed = self
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .discard(pid);
        drop(removed);
    }

    fn watch_result(&self, pid: RawWord) {
        self.results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch(pid);
    }

    /// Drops every recorded exit record, after releasing the lock.
    pub fn clear_completed_records(&self) {
        let removed = self
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        drop(removed);
    }

    /// Waits until no process is live or still running its exit hooks, no `on_load`
    /// function is pending, and no scheduler has queued spawns, control work or
    /// migrations. Returns whether that happened within `timeout`.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let no_on_loads = || !self.code.has_on_loads.load(Ordering::Acquire);
        let mut guard = self.done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        while !self.dir.is_idle(no_on_loads) {
            let mut wait = Duration::from_millis(1);
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                wait = wait.min(left);
            }
            (guard, _) = self
                .done_pair
                .1
                .wait_timeout(guard, wait)
                .unwrap_or_else(|e| e.into_inner());
        }
        true
    }

    /// Stops the scheduler threads and waits for them. Returns how many of them ended in a
    /// panic rather than a clean stop, so a caller reporting a drained VM can tell.
    pub fn shutdown_and_join(&mut self) -> usize {
        let handles = {
            let mut guard = self
                .worker_spawner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            self.shutdown.store(true, Ordering::Release);
            core::mem::take(&mut guard.handles)
        };
        self.code.abandon(self.code.lock());
        for shard in &self.dir.shards {
            shard.doorbell.notify();
        }
        handles
            .into_iter()
            .map(|handle| handle.join())
            .filter(Result::is_err)
            .count()
    }
}

impl Drop for MultiSchedulerPool {
    fn drop(&mut self) {
        let _ = self.shutdown_and_join();
    }
}

/// A code operation's outcome, until the code view that holds its result is published.
#[derive(Clone, Copy)]
struct CodeOpAnswer {
    receipt: CodeOpReceiptKey,
    module: u32,
    generation: Option<u32>,
    outcome: CodeOpOutcome,
}

impl CodeOpAnswer {
    /// Records the caller's receipt. `published` is the view that holds the result.
    /// Returns the settled watch, if any, for the caller to invoke after publishing.
    fn record(self, published: &CodeServer) -> Option<SettledCodeOpWatch> {
        published.record_code_op_outcome(
            self.receipt,
            CodeOpResult {
                module: self.module,
                expected_gen: self.generation,
                published_cs_ver: published.view_version(),
                outcome: self.outcome,
            },
        )
    }
}

/// A generation a load installed or staged, and what its caller learns.
type LoadedGeneration = (u32, CodeOpOutcome);

impl CodeOpAnswer {
    /// The answer to a load whose caller waits on `module`.
    fn of_load(
        receipt: CodeOpReceiptKey,
        module: u32,
        staged: Result<LoadedGeneration, CodeOpOutcome>,
    ) -> Self {
        let (generation, outcome) = match staged {
            Ok((generation, outcome)) => (Some(generation), outcome),
            Err(refused) => (None, refused),
        };
        Self {
            receipt,
            module,
            generation,
            outcome,
        }
    }
}

/// What the caller of a load learns when the code server did not stage its image.
fn refused_load_outcome(error: CodeLoadError) -> CodeOpOutcome {
    match error {
        CodeLoadError::OnLoadAlreadyPending => CodeOpOutcome::OnLoadInProgress,
        CodeLoadError::NotPurged => CodeOpOutcome::NotPurged,
        CodeLoadError::AlreadyLoaded => CodeOpOutcome::AlreadyLoaded,
        CodeLoadError::NoPendingOnLoad | CodeLoadError::IncompatibleSignature(_) => {
            CodeOpOutcome::Refused
        }
    }
}

/// What `erlang:finish_loading/1` learns when its code, starting with `first`, is accepted.
fn finish_loading_outcome(first: &PreparedCode) -> CodeOpOutcome {
    if first.has_on_load() {
        CodeOpOutcome::OnLoadPending
    } else {
        CodeOpOutcome::Loaded
    }
}

/// Whether an `on_load` owner returned `ok`.
fn on_load_returned_ok(record: &CompletedActorRecord) -> bool {
    record.normal_return.as_ref().and_then(|d| d.as_atom()) == Some(ATOM_OK)
}

/// What a Rust loader learns from its `on_load` owner's record, `current` being the module
/// if it became current.
fn on_load_result(
    record: Option<CompletedActorRecord>,
    current: Option<Arc<CodeModule>>,
) -> Result<Arc<CodeModule>, CodeOnLoadFailure> {
    match (current, record) {
        (Some(module), _) => Ok(module),
        (None, None) => Err(CodeOnLoadFailure::TimedOut),
        (None, Some(record)) => Err(if on_load_returned_ok(&record) {
            CodeOnLoadFailure::Load(CodeLoadError::NoPendingOnLoad)
        } else if let Some(value) = record.normal_return {
            CodeOnLoadFailure::ReturnedNonOk(value)
        } else {
            CodeOnLoadFailure::Crashed(record.exit_reason)
        }),
    }
}

/// Applies a delete or the end of an `on_load` call. Also returns whether a pending image
/// was settled. The coordinators take purge steps themselves.
fn apply_code_op(cs: &mut CodeServer, op: StagedCodeOp) -> (CodeOpAnswer, bool) {
    match op {
        StagedCodeOp::Delete { module, receipt } => {
            let outcome = cs.delete_module_outcome(module);
            let generation = (outcome == CodeOpOutcome::Deleted)
                .then(|| cs.active_id_of(module))
                .flatten();
            if outcome == CodeOpOutcome::Deleted {
                let _ = cs.delete_module(module);
            }
            let answer = CodeOpAnswer {
                receipt,
                module,
                generation,
                outcome,
            };
            (answer, false)
        }
        StagedCodeOp::FinishOnLoad {
            module,
            receipt,
            expected_gen,
            keep,
        } => {
            let outcome = cs.finish_on_load(module, expected_gen, keep);
            let answer = CodeOpAnswer {
                receipt,
                module,
                generation: Some(expected_gen),
                outcome,
            };
            (answer, outcome != CodeOpOutcome::Refused)
        }
        StagedCodeOp::Purge { .. } => unreachable!("a coordinator takes purge steps itself"),
    }
}

/// Reports that a module became current or that its `on_load` function finished.
fn on_load_event(mod_atom: u32, mod_id: Option<u32>, owner_pid: Option<RawWord>) -> CodeEvent {
    CodeEvent {
        kind: CodeEventKind::OnLoad,
        mod_atom,
        mod_id,
        owner_pid,
        moved_to_on_load: false,
    }
}

/// Reports an answered code operation on a module.
fn code_op_event(mod_atom: u32, mod_id: Option<u32>) -> CodeEvent {
    CodeEvent {
        kind: CodeEventKind::CodeOp,
        mod_atom,
        mod_id,
        owner_pid: None,
        moved_to_on_load: false,
    }
}

/// A module whose `on_load` owner process is still running, and what started it.
#[derive(Clone, Copy)]
struct ActiveOnLoad {
    module: u32,
    /// The generation staged for `module`, the only one this may settle.
    mod_id: u32,
    owner: RawWord,
    requester: OnLoadRequester,
}

/// What started an `on_load` image, and so who learns its outcome.
#[derive(Clone, Copy)]
enum OnLoadRequester {
    /// A staged load, with the receipt its caller waits for, if any.
    Load(Option<CodeOpReceiptKey>),
    /// Autoloading a module that a call or `code:ensure_loaded/1` needed.
    Autoload,
    /// A thread in [`MultiSchedulerPool::load_beam_module`], which settles the image itself
    /// unless the VM stops first.
    Direct,
}

impl ActiveOnLoad {
    /// Settles whether the image became current: marks a failed autoload, and
    /// returns the answer for a waiting load caller, to record once the code view that
    /// holds the result is published.
    fn answer(self, code: &CodeServer, loaded: bool) -> Option<CodeOpAnswer> {
        match self.requester {
            OnLoadRequester::Load(receipt) => {
                receipt.map(|receipt| self.load_answer(receipt, loaded))
            }
            // Waiters re-run their call and must not autoload the image again.
            OnLoadRequester::Autoload if !loaded => {
                code.mark_on_load_failed(self.module);
                None
            }
            OnLoadRequester::Autoload | OnLoadRequester::Direct => None,
        }
    }

    fn load_answer(self, receipt: CodeOpReceiptKey, loaded: bool) -> CodeOpAnswer {
        CodeOpAnswer {
            receipt,
            module: self.module,
            generation: Some(self.mod_id),
            outcome: if loaded {
                CodeOpOutcome::Loaded
            } else {
                CodeOpOutcome::OnLoadFailed
            },
        }
    }
}

/// Tells the code coordinator when every worker has passed a point between turns since a
/// purge closed an old generation, and whether any of them found a process using it.
///
/// No process moves between workers while a generation is closed. One that left just
/// before its worker saw that can miss both scans, so a changed `emigrations` count calls
/// for another round.
struct PurgeBarrier {
    /// The round each worker still has to look for, or zero.
    owed: Box<[AtomicU64]>,
    round: Mutex<PurgeRound>,
    /// Every worker has looked, so the coordinator can finish the purge.
    ready: AtomicBool,
    /// Processes that moved between workers so far.
    emigrations: AtomicU64,
}

/// One question to every worker. An answer counts only for the round it was asked in.
#[derive(Default)]
struct PurgeRound {
    /// Goes up with every round, and when one is withdrawn.
    barrier_gen: u64,
    /// How many workers have not answered.
    acks_remaining: usize,
    /// The generation to look for, or `None` when only the safe point matters.
    target: Option<u32>,
    has_holder: bool,
}

impl PurgeBarrier {
    fn new(workers: usize) -> Self {
        Self {
            owed: (0..workers).map(|_| AtomicU64::new(0)).collect(),
            round: Mutex::default(),
            ready: AtomicBool::new(false),
            emigrations: AtomicU64::new(0),
        }
    }

    fn round(&self) -> MutexGuard<'_, PurgeRound> {
        self.round.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks every started worker to look for `target`, and returns the round. A worker that
    /// starts later begins with the closed generation in its view and runs no process that
    /// entered it before.
    fn arm(&self, dir: &PidSlotDirectory, target: Option<u32>) -> u64 {
        let mut round = self.round();
        core::sync::atomic::fence(Ordering::SeqCst);
        let started: Vec<usize> = (0..self.owed.len())
            .filter(|&i| dir.shards[i].is_worker_started())
            .collect();
        let barrier_gen = round.barrier_gen + 1;
        *round = PurgeRound {
            barrier_gen,
            acks_remaining: started.len(),
            target,
            has_holder: false,
        };
        self.ready.store(false, Ordering::Release);
        for i in started {
            self.owed[i].store(barrier_gen, Ordering::Release);
            dir.shards[i].doorbell.notify();
        }
        barrier_gen
    }

    /// Looks for the target on this worker, which is between turns, if asked to. Processes
    /// on their way here settle first.
    fn acknowledge(&self, shard: &mut SchedulerShard) {
        let Some((barrier_gen, target)) = self.take_request(shard.sched_id) else {
            return;
        };
        shard.refresh_code_view();
        shard.drain_pending_spawns();
        let holds = target.is_some_and(|target| shard.holds_mod_id(target));
        if self.answer(barrier_gen, holds) {
            shard.dir.shards[0].doorbell.notify();
        }
    }

    /// The round a worker has to answer, and its target.
    fn take_request(&self, sched_id: u16) -> Option<(u64, Option<u32>)> {
        let owed = &self.owed[sched_id as usize];
        if owed.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let barrier_gen = owed.swap(0, Ordering::AcqRel);
        let round = self.round();
        (round.barrier_gen == barrier_gen).then_some((barrier_gen, round.target))
    }

    /// Counts one worker's answer, unless its round is over. Returns whether it was the last.
    fn answer(&self, barrier_gen: u64, holds: bool) -> bool {
        let mut round = self.round();
        if round.barrier_gen != barrier_gen {
            return false;
        }
        round.has_holder |= holds;
        round.acks_remaining -= 1;
        let last = round.acks_remaining == 0;
        if last {
            self.ready.store(true, Ordering::Release);
        }
        last
    }

    /// Whether a worker found a process using the target, once all have answered
    /// `barrier_gen`.
    fn result(&self, barrier_gen: u64) -> Option<bool> {
        let round = self.round();
        if round.barrier_gen != barrier_gen || round.acks_remaining != 0 {
            return None;
        }
        self.ready.store(false, Ordering::Release);
        Some(round.has_holder)
    }

    /// Withdraws the current round. Answers still on their way count for nothing.
    fn disarm(&self) {
        let mut round = self.round();
        round.barrier_gen += 1;
        self.ready.store(false, Ordering::Release);
        for owed in &self.owed {
            owed.store(0, Ordering::Release);
        }
    }
}

/// A purge waiting for [`PurgeBarrier`].
struct PendingPurge {
    module: u32,
    old_id: u32,
    /// The round that asks the workers about `old_id`.
    barrier_gen: u64,
    /// [`PurgeBarrier::emigrations`] when the workers were asked.
    emigrations: u64,
    goal: PurgeGoal,
}

enum PurgeGoal {
    /// Leave the generation closed for `erts_code_purger` to check the processes.
    Prepare(CodeOpReceiptKey),
    /// Remove the generation unless a process uses it.
    Remove(CodeOpReceiptKey),
    /// The same, to load this module over it.
    Load(Box<DecodedLoad>),
}

/// A queued image, decoded.
struct DecodedLoad {
    /// The module its caller waits on.
    requested: u32,
    module: CodeModule,
    source: ImageSource,
    origin: Option<LoadOrigin>,
    receipt: Option<CodeOpReceiptKey>,
}

#[derive(Default)]
struct CoordinatorState {
    on_loads: Vec<ActiveOnLoad>,
    /// Queued loads and code operations wait until this purge ends.
    purge: Option<PendingPurge>,
    /// A worker is decoding a queued load, and the ones behind it wait.
    decoding: bool,
    /// The modules workers are fetching from the code path.
    autoloading: Vec<u32>,
}

thread_local! {
    static CODE_COORDINATOR: std::cell::OnceCell<std::sync::Weak<CodeCoordinator>> =
        const { std::cell::OnceCell::new() };
}

/// Hands the registered code server a view containing every autoload published before
/// the handoff. A fetch still outside the coordinator's lock checks ownership on return.
pub(crate) fn hand_off_boot_autoload(
    view: &CodeServer,
    dir: &PidSlotDirectory,
    name: u32,
    caller: RawWord,
) -> Option<Vec<(u32, Option<LoadOrigin>)>> {
    let transfer = |code: &CodeServer| {
        if dir.whereis_name(name) != Some(caller) || !code.hand_off_autoload() {
            return None;
        }
        Some(
            code.loaded_module_atoms()
                .into_iter()
                .map(|module| (module, code.load_origin(module)))
                .collect(),
        )
    };
    CODE_COORDINATOR.with(|active| {
        if let Some(coord) = active.get().and_then(std::sync::Weak::upgrade)
            && std::ptr::eq(dir, coord.dir.as_ref())
        {
            let _guard = coord.lock();
            transfer(&coord.latest())
        } else {
            // Simulated schedulers publish code synchronously between turns.
            transfer(view)
        }
    })
}

/// The worker pool's code coordinator, which decides every change to its code. Whichever
/// worker finds work does it, holding `state` for each decision but not while it reads
/// files or decodes modules.
///
/// Once the VM has halted or shuts down, no purge and no `on_load` function starts: both
/// need running workers, and [`Self::abandon`] has ended those under way.
struct CodeCoordinator {
    state: Mutex<CoordinatorState>,
    latest: Arc<RwLock<Arc<CodeServer>>>,
    /// Changes with every publication of `latest`.
    version: AtomicU64,
    /// Whether `state.on_loads` has entries.
    has_on_loads: AtomicBool,
    barrier: PurgeBarrier,
    dir: Arc<PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    results: SharedCompletedRecords,
    done_pair: Arc<(Mutex<()>, Condvar)>,
    /// Set under `state`, with the cleanup that a halt calls for.
    halt_status: Arc<AtomicI64>,
    shutdown: Arc<AtomicBool>,
}

impl CodeCoordinator {
    #[allow(clippy::too_many_arguments)]
    fn new(
        latest: Arc<RwLock<Arc<CodeServer>>>,
        dir: &Arc<PidSlotDirectory>,
        atoms: &Arc<AtomTable>,
        results: &SharedCompletedRecords,
        done_pair: &Arc<(Mutex<()>, Condvar)>,
        halt_status: &Arc<AtomicI64>,
        shutdown: &Arc<AtomicBool>,
        on_loads: Vec<ActiveOnLoad>,
    ) -> Self {
        Self {
            latest,
            version: AtomicU64::new(1),
            has_on_loads: AtomicBool::new(!on_loads.is_empty()),
            state: Mutex::new(CoordinatorState {
                on_loads,
                ..CoordinatorState::default()
            }),
            barrier: PurgeBarrier::new(dir.shards.len()),
            dir: Arc::clone(dir),
            atoms: Arc::clone(atoms),
            results: Arc::clone(results),
            done_pair: Arc::clone(done_pair),
            halt_status: Arc::clone(halt_status),
            shutdown: Arc::clone(shutdown),
        }
    }

    /// Whether the VM has halted or shuts down. The caller holds `state`.
    fn is_stopped(&self) -> bool {
        self.halt_status.load(Ordering::Acquire) != NO_HALT_STATUS
            || self.shutdown.load(Ordering::Acquire)
    }

    fn lock(&self) -> MutexGuard<'_, CoordinatorState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn latest(&self) -> Arc<CodeServer> {
        Arc::clone(&self.latest.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Makes `working` the latest view. The caller holds `state`.
    fn publish(&self, working: &mut Arc<CodeServer>) {
        Arc::make_mut(working).advance_view_version();
        *self.latest.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(working);
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    /// Takes the record of an `on_load` owner whose exit hooks have run.
    fn take_finished(&self, owner: RawWord) -> Option<CompletedActorRecord> {
        let mut results = self.results.lock().unwrap_or_else(|e| e.into_inner());
        results
            .is_waiter_ready(owner)
            .then(|| results.take(owner))
            .flatten()
    }

    /// Stops an `on_load` owner whose image was discarded, and forgets its record.
    fn kill_owner(&self, owner: RawWord) {
        let record = self
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .discard(owner);
        drop(record);
        let _ = self.dir.send_signal(
            owner,
            SignalEnvelope::Exit {
                from: RawWord::nil(),
                reason: DetachedTerm::immediate(RawWord::atom(self.dir.atom_kill)),
                linked: false,
                direct_kill: true,
                seq_token: None,
            },
        );
    }

    /// Halts the VM with `status` unless it has halted already. Whoever sees the status and
    /// clears it finds the cleanup done.
    fn halt(&self, status: i32) {
        let state = self.lock();
        let _ = self.halt_status.compare_exchange(
            NO_HALT_STATUS,
            i64::from(status),
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        self.abandon(state);
    }

    /// Ends what only running workers could finish, when the VM halts or shuts down:
    /// images whose `on_load` function is running are discarded, and an old generation that
    /// a purge closed takes calls again. Rust callers learn that the VM stopped.
    fn abandon(&self, mut state: MutexGuard<'_, CoordinatorState>) {
        let mut pass = CodePass::new(self);
        let on_loads = core::mem::take(&mut state.on_loads);
        for active in &on_loads {
            pass.working_mut()
                .finish_on_load(active.module, active.mod_id, false);
            pass.events.push(on_load_event(
                active.module,
                Some(active.mod_id),
                Some(active.owner),
            ));
            if let OnLoadRequester::Load(Some(receipt)) = active.requester
                && RawWord(receipt.caller).as_pid().is_some()
            {
                pass.answers.push(active.load_answer(receipt, false));
            }
        }
        if let Some(purge) = state.purge.take() {
            self.barrier.disarm();
            pass.keep_old_code(purge);
        }
        if pass.working.purge_prepared().is_some()
            && let Some((module, old_id)) = pass.working_mut().abort_prepared_purge()
        {
            pass.events.push(code_op_event(module, old_id));
        }
        let mut all_settled = pass.publish(self, &state);
        let working = pass.working;
        drop(state);
        // Set the stopped flag and drain host watches only after the rolled-back
        // code view is published and coordinator locks are released, so a racing
        // watch cannot observe VmStopped before rollback publication is visible.
        all_settled.extend(working.stop_code_op_watches());
        for s in all_settled {
            s.invoke();
        }
        for active in on_loads {
            self.kill_owner(active.owner);
        }
    }
}

/// One turn at the code coordinator: a working copy of the code view, and what the others
/// learn once it is published.
struct CodePass {
    working: Arc<CodeServer>,
    changed: bool,
    answers: Vec<CodeOpAnswer>,
    events: Vec<CodeEvent>,
    /// `on_load` owners to start, with their schedulers.
    owners: Vec<(u16, PendingSpawn)>,
}

impl CodePass {
    /// The caller holds the coordinator's state until it publishes.
    fn new(coord: &CodeCoordinator) -> Self {
        Self {
            working: coord.latest(),
            changed: false,
            answers: Vec::new(),
            events: Vec::new(),
            owners: Vec::new(),
        }
    }

    fn working_mut(&mut self) -> &mut CodeServer {
        self.changed = true;
        Arc::make_mut(&mut self.working)
    }

    /// Publishes the changes, then everything that follows from them. A caller reads its
    /// answer only from a view that holds the result. Returns the settled watches for the
    /// caller to invoke after releasing the coordinator's locks.
    fn publish(
        &mut self,
        coord: &CodeCoordinator,
        state: &CoordinatorState,
    ) -> Vec<SettledCodeOpWatch> {
        coord
            .has_on_loads
            .store(!state.on_loads.is_empty(), Ordering::Release);
        if core::mem::take(&mut self.changed) {
            coord.publish(&mut self.working);
        }
        let mut rust_waits = false;
        let mut settled = Vec::new();
        for answer in self.answers.drain(..) {
            rust_waits |= RawWord(answer.receipt.caller).as_pid().is_none();
            settled.extend(answer.record(&self.working));
        }
        if rust_waits {
            let _guard = coord.done_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            coord.done_pair.1.notify_all();
        }
        for (sched_id, owner) in self.owners.drain(..) {
            coord.dir.shards[sched_id as usize].enqueue_spawn(owner);
        }
        for event in self.events.drain(..) {
            for shard in &coord.dir.shards {
                shard.push_code_event(event);
            }
        }
        settled
    }

    /// Answers a code operation and wakes its caller, with any process whose fun call
    /// waited for a purge of the module.
    fn answer(&mut self, answer: CodeOpAnswer) {
        self.events
            .push(code_op_event(answer.module, answer.generation));
        self.answers.push(answer);
    }

    /// Answers a load that is over.
    fn answer_load(
        &mut self,
        module: u32,
        receipt: Option<CodeOpReceiptKey>,
        staged: Result<LoadedGeneration, CodeOpOutcome>,
    ) {
        match receipt {
            Some(receipt) => self.answer(CodeOpAnswer::of_load(receipt, module, staged)),
            None => self
                .events
                .push(code_op_event(module, staged.ok().map(|(id, _)| id))),
        }
    }

    /// Stages `module` and prepares the process that runs its `on_load` function at `epc`.
    /// Returns the staged generation and that process.
    fn stage_owner(
        &mut self,
        coord: &CodeCoordinator,
        sched_hint: u16,
        module: CodeModule,
        epc: u32,
        origin: Option<LoadOrigin>,
    ) -> Result<(u32, RawWord), CodeLoadError> {
        let mod_atom = module.name_atom;
        let (sched_id, owner, slot_idx) = coord.dir.reserve_pid_local_or_round_robin(sched_hint);
        let mod_id = match Arc::make_mut(&mut self.working)
            .stage_on_load_with_origin(module, owner, origin)
        {
            Ok((mod_id, _)) => mod_id,
            Err(error) => {
                coord.dir.release_pid(owner);
                return Err(error);
            }
        };
        self.changed = true;
        // Watched once staged and before it runs, so every owner that runs leaves a record
        // and no other does.
        coord
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch(owner);
        let spawn = PendingSpawn {
            pid: owner,
            slot_idx,
            target: SpawnTarget::BeamOnLoad {
                mod_atom,
                mod_id,
                entry_pc: epc,
            },
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 0,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        self.owners.push((sched_id, spawn));
        Ok((mod_id, owner))
    }

    /// Settles the images whose `on_load` function has finished.
    fn finish_on_loads(&mut self, coord: &CodeCoordinator, state: &mut CoordinatorState) {
        let mut idx = 0usize;
        while idx < state.on_loads.len() {
            let active = state.on_loads[idx];
            let record = match active.requester {
                OnLoadRequester::Direct => None,
                OnLoadRequester::Load(_) | OnLoadRequester::Autoload => {
                    coord.take_finished(active.owner)
                }
            };
            let Some(record) = record else {
                idx += 1;
                continue;
            };
            state.on_loads.swap_remove(idx);
            let loaded = self.working_mut().finish_on_load(
                active.module,
                active.mod_id,
                on_load_returned_ok(&record),
            ) == CodeOpOutcome::Loaded;
            self.events.push(on_load_event(
                active.module,
                Some(active.mod_id),
                Some(active.owner),
            ));
            // An early wake can have left the caller on the code-op list instead of the
            // `on_load` one.
            if let Some(answer) = active.answer(&self.working, loaded) {
                self.answer(answer);
            }
        }
    }

    /// Installs one image, after the purge it calls for.
    fn begin_load(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        sched_id: u16,
        load: Box<DecodedLoad>,
    ) {
        let name = load.module.name_atom;
        if self.working.load_purges(name, load.receipt) {
            self.start_purge(coord, state, name, PurgeGoal::Load(load));
        } else {
            self.install(coord, state, sched_id, load);
        }
    }

    /// Installs one image, or starts its `on_load` function. An image whose load options
    /// changed, as they can during a purge, goes back to the head of the queue instead, to
    /// be decoded again.
    fn install(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        sched_id: u16,
        load: Box<DecodedLoad>,
    ) {
        let DecodedLoad {
            requested,
            module,
            source,
            origin,
            receipt,
        } = *load;
        if source.options != self.working.load_options() {
            self.working.restage_binary_load(StagedBinaryLoad::Image {
                module: requested,
                image: StagedImage::Bytes(source.bytes),
                origin,
                receipt,
            });
            return;
        }
        let name = module.name_atom;
        let Some(epc) = module.on_load_entry_pc else {
            let loaded = self.working_mut().load_with_origin(module, origin);
            if let Ok(id) = loaded {
                self.events.push(on_load_event(name, Some(id), None));
            }
            self.answer_load(
                requested,
                receipt,
                loaded
                    .map(|id| (id, CodeOpOutcome::Loaded))
                    .map_err(refused_load_outcome),
            );
            return;
        };
        match self.stage_owner(coord, sched_id, module, epc, origin) {
            Ok((mod_id, owner)) => {
                state.on_loads.push(ActiveOnLoad {
                    module: name,
                    mod_id,
                    owner,
                    requester: OnLoadRequester::Load(receipt),
                });
                self.events.push(CodeEvent {
                    owner_pid: Some(owner),
                    moved_to_on_load: true,
                    ..code_op_event(name, Some(mod_id))
                });
            }
            Err(error) => {
                self.answer_load(requested, receipt, Err(refused_load_outcome(error)));
            }
        }
    }

    /// Answers a load that installed or staged `loaded`, with `outcome` unless refused.
    fn answer_installed(
        &mut self,
        requested: u32,
        receipt: Option<CodeOpReceiptKey>,
        loaded: Result<Vec<(u32, u32)>, CodeLoadError>,
        outcome: CodeOpOutcome,
    ) {
        let staged = loaded.map_err(refused_load_outcome).map(|loaded| {
            if outcome == CodeOpOutcome::Loaded {
                for &(name, mod_id) in &loaded {
                    self.events.push(on_load_event(name, Some(mod_id), None));
                }
            }
            (loaded[0].1, outcome)
        });
        self.answer_load(requested, receipt, staged);
    }

    /// Closes `module`'s old generation and asks the workers about it. The module has one.
    fn start_purge(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        module: u32,
        goal: PurgeGoal,
    ) {
        let Some(old_id) = self.working_mut().begin_purge(module) else {
            return;
        };
        self.publish(coord, state);
        self.ask_workers(coord, state, module, old_id, goal);
    }

    fn ask_workers(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        module: u32,
        old_id: u32,
        goal: PurgeGoal,
    ) {
        let target = match goal {
            PurgeGoal::Prepare(_) => None,
            PurgeGoal::Remove(_) | PurgeGoal::Load(_) => Some(old_id),
        };
        state.purge = Some(PendingPurge {
            module,
            old_id,
            emigrations: coord.barrier.emigrations.load(Ordering::Acquire),
            barrier_gen: coord.barrier.arm(&coord.dir, target),
            goal,
        });
    }

    /// Takes one step of a purge, or starts it when the workers have to take part.
    fn take_purge_step(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        module: u32,
        receipt: CodeOpReceiptKey,
        step: PurgeStep,
    ) {
        let generation = self.working.old_id_of(module);
        let prepared = self.working.purge_prepared() == Some(module);
        let outcome = match (step, generation) {
            (PurgeStep::Abort, _) => {
                if let Some(old_id) = generation {
                    self.working_mut().abort_purge(old_id);
                }
                CodeOpOutcome::NotPurged
            }
            (_, None) => CodeOpOutcome::NoOldCode,
            (PurgeStep::Soft, Some(_)) if prepared => CodeOpOutcome::NotPurged,
            (PurgeStep::Prepare, Some(_)) => {
                return self.start_purge(coord, state, module, PurgeGoal::Prepare(receipt));
            }
            (PurgeStep::Complete | PurgeStep::Soft, Some(_)) => {
                return self.start_purge(coord, state, module, PurgeGoal::Remove(receipt));
            }
        };
        if prepared && step != PurgeStep::Soft {
            self.working.set_purge_prepared(None);
        }
        self.answer(CodeOpAnswer {
            receipt,
            module,
            generation,
            outcome,
        });
    }

    /// Finishes the purge under way once every worker has looked.
    fn finish_purge(
        &mut self,
        coord: &CodeCoordinator,
        state: &mut CoordinatorState,
        sched_id: u16,
    ) {
        let Some(has_holder) = state
            .purge
            .as_ref()
            .and_then(|purge| coord.barrier.result(purge.barrier_gen))
        else {
            return;
        };
        let Some(purge) = state.purge.take() else {
            return;
        };
        let PendingPurge { module, old_id, .. } = purge;
        if let PurgeGoal::Prepare(receipt) = purge.goal {
            self.working.set_purge_prepared(Some(module));
            self.answer(CodeOpAnswer {
                receipt,
                module,
                generation: Some(old_id),
                outcome: CodeOpOutcome::PurgePrepared,
            });
            return;
        }
        if has_holder {
            match purge.goal {
                // The old code is not in the way of this load.
                PurgeGoal::Load(load) if !self.working.needs_purge(module) => {
                    self.working_mut().abort_purge(old_id);
                    self.install(coord, state, sched_id, load);
                }
                goal => self.keep_old_code(PendingPurge { goal, ..purge }),
            }
            return;
        }
        if coord.barrier.emigrations.load(Ordering::Acquire) != purge.emigrations {
            self.ask_workers(coord, state, module, old_id, purge.goal);
            return;
        }
        self.working_mut().purge(module, |_| 0);
        match purge.goal {
            PurgeGoal::Load(load) => self.install(coord, state, sched_id, load),
            PurgeGoal::Prepare(receipt) | PurgeGoal::Remove(receipt) => {
                self.release_prepared(module);
                self.answer(CodeOpAnswer {
                    receipt,
                    module,
                    generation: Some(old_id),
                    outcome: CodeOpOutcome::Purged,
                });
            }
        }
    }

    /// Ends a purge that cannot remove the old generation, which takes calls again.
    fn keep_old_code(&mut self, purge: PendingPurge) {
        let PendingPurge { module, old_id, .. } = purge;
        self.working_mut().abort_purge(old_id);
        match purge.goal {
            PurgeGoal::Load(load) => {
                self.answer_load(module, load.receipt, Err(CodeOpOutcome::NotPurged));
            }
            PurgeGoal::Prepare(receipt) | PurgeGoal::Remove(receipt) => {
                self.release_prepared(module);
                self.answer(CodeOpAnswer {
                    receipt,
                    module,
                    generation: Some(old_id),
                    outcome: CodeOpOutcome::NotPurged,
                });
            }
        }
    }

    /// Ends `erts_code_purger`'s claim on `module`, if it has one.
    fn release_prepared(&self, module: u32) {
        if self.working.purge_prepared() == Some(module) {
            self.working.set_purge_prepared(None);
        }
    }
}

/// What the code path held for a module, read without the coordinator's state.
struct AutoloadFetch {
    /// [`CodeServer::autoload_source_version`] before the read.
    source: u64,
    options: LoadOptions,
    image: Option<(CodeModule, LoadOrigin)>,
}

impl AutoloadFetch {
    fn new(code: &CodeServer, atoms: &AtomTable, mod_atom: u32) -> Self {
        let source = code.autoload_source_version();
        let options = code.load_options();
        let image = atoms
            .resolve(mod_atom)
            .and_then(|name| code.read_autoload(&name))
            .and_then(|(bytes, origin)| {
                let module = code
                    .take_prelowered_for_bytes(&bytes, options)
                    .or_else(|| load_beam_module_with(&bytes, atoms, options).ok())?;
                // Bytes that name another module load under neither name.
                (module.name_atom == mod_atom).then_some((module, origin))
            });
        Self {
            source,
            options,
            image,
        }
    }

    /// Whether a fetch now would read the same source with the same options.
    fn is_current(&self, code: &CodeServer) -> bool {
        self.source == code.autoload_source_version() && self.options == code.load_options()
    }

    /// Records a fetch failure or returns the decoded image with its origin.
    fn accept(self, code: &CodeServer, mod_atom: u32) -> Option<(CodeModule, LoadOrigin)> {
        if self.image.is_none() {
            code.mark_autoload_failed_from(mod_atom, self.source);
        }
        self.image
    }
}

fn pool_service_code_traps(shard: &mut SchedulerShard, coord: &CodeCoordinator) {
    let settled = run_code_pass(shard, coord);
    for s in settled {
        s.invoke();
    }
}

fn run_code_pass(shard: &mut SchedulerShard, coord: &CodeCoordinator) -> Vec<SettledCodeOpWatch> {
    let mut state = coord.lock();
    let mut pass = CodePass::new(coord);
    let mut all_settled: Vec<SettledCodeOpWatch> = Vec::new();

    if coord.is_stopped() {
        return all_settled;
    }

    // 1. Finalize any completed `-on_load` owner processes, and the purge under way.
    pass.finish_on_loads(coord, &mut state);
    pass.finish_purge(coord, &mut state, shard.sched_id);

    // 2. Commit any staged `code:load_binary/3` / `erlang:load_module/2` payloads.
    while state.purge.is_none()
        && !state.decoding
        && let Some(load) = pass.working.pop_staged_binary_load()
    {
        let (requested, image, origin, receipt) = match load {
            StagedBinaryLoad::Image {
                module,
                image,
                origin,
                receipt,
            } => (module, image, origin, receipt),
            StagedBinaryLoad::Prepared { code, receipt } => {
                let Some(first) = code.first() else {
                    continue;
                };
                let outcome = finish_loading_outcome(first);
                let loaded = pass.working_mut().finish_loading(&code);
                pass.answer_installed(first.name_atom(), Some(receipt), loaded, outcome);
                continue;
            }
        };
        let (module, source) = match image {
            StagedImage::DecodedFrom(module, source)
                if source.options == pass.working.load_options() =>
            {
                (Ok(*module), source)
            }
            StagedImage::DecodedFrom(_, ImageSource { bytes, .. }) | StagedImage::Bytes(bytes) => {
                state.decoding = true;
                all_settled.extend(pass.publish(coord, &state));
                let decoded = loop {
                    drop(state);
                    let options = pass.working.load_options();
                    let module = load_beam_module_with(&bytes, &coord.atoms, options);
                    state = coord.lock();
                    pass.working = coord.latest();
                    if coord.is_stopped() {
                        break None;
                    }
                    if pass.working.load_options() == options {
                        break Some((module, options));
                    }
                };
                state.decoding = false;
                let Some((module, options)) = decoded else {
                    // It waits with the other queued loads until the VM runs again.
                    pass.working.restage_binary_load(StagedBinaryLoad::Image {
                        module: requested,
                        image: StagedImage::Bytes(bytes),
                        origin,
                        receipt,
                    });
                    return all_settled;
                };
                (module, ImageSource { bytes, options })
            }
        };
        match module {
            Ok(module) => {
                let load = Box::new(DecodedLoad {
                    requested,
                    module,
                    source,
                    origin,
                    receipt,
                });
                pass.begin_load(coord, &mut state, shard.sched_id, load);
            }
            Err(_) => pass.answer_load(requested, receipt, Err(CodeOpOutcome::Refused)),
        }
    }

    // 2b. Apply staged generation changes in request order, after the loads above.
    while state.purge.is_none()
        && !state.decoding
        && let Some(op) = pass.working.pop_staged_code_op()
    {
        if let StagedCodeOp::Purge {
            module,
            receipt,
            step,
        } = op
        {
            pass.take_purge_step(coord, &mut state, module, receipt, step);
            continue;
        }
        let (answer, settled_on_load) = apply_code_op(pass.working_mut(), op);
        if settled_on_load {
            pass.events
                .push(on_load_event(answer.module, answer.generation, None));
        }
        pass.answer(answer);
    }

    // 3. Service local lazy `.beam` autoload traps and deferred spawns.
    let mut local_autoload_wakes: Vec<(u32, bool)> = Vec::new();
    let mut requested_mods: Vec<u32> = Vec::new();
    let waiting_mods = shard.autoload_waiters.iter().map(|&(m, _)| m);
    let deferred_mods = shard.deferred_spawns.iter().map(|&(m, _)| m).filter(|&m| {
        // These start when the module's `on_load` function has finished.
        pass.working.get_active(m).is_some() || !pass.working.has_pending_on_load(m)
    });
    for m in waiting_mods.chain(deferred_mods) {
        if !requested_mods.contains(&m) {
            requested_mods.push(m);
        }
    }

    for mod_atom in requested_mods {
        if !pass.working.has_autoload_candidate(mod_atom) {
            let on_load_runs = pass.working.get_active(mod_atom).is_none()
                && pass.working.has_pending_on_load(mod_atom);
            local_autoload_wakes.push((mod_atom, on_load_runs));
            continue;
        }
        // Another worker's event wakes the processes here too.
        if state.autoloading.contains(&mod_atom) {
            continue;
        }
        state.autoloading.push(mod_atom);
        all_settled.extend(pass.publish(coord, &state));
        let source_lock = pass.working.autoload_source_lock();
        let (fetched, source_unchanged) = loop {
            drop(state);
            let fetched = AutoloadFetch::new(&pass.working, &coord.atoms, mod_atom);
            state = coord.lock();
            let source_unchanged = source_lock.lock().unwrap_or_else(|e| e.into_inner());
            pass.working = coord.latest();
            if coord.is_stopped() {
                state.autoloading.retain(|&m| m != mod_atom);
                return all_settled;
            }
            if !pass.working.has_autoload_candidate(mod_atom) {
                break (None, source_unchanged);
            }
            if fetched.is_current(&pass.working) {
                break (fetched.accept(&pass.working, mod_atom), source_unchanged);
            }
        };
        state.autoloading.retain(|&m| m != mod_atom);

        let mut owner_pid = None;
        if let Some((module, origin)) = fetched {
            let installed = if let Some(epc) = module.on_load_entry_pc {
                pass.stage_owner(coord, shard.sched_id, module, epc, Some(origin))
                    .map(|(mod_id, owner)| {
                        state.on_loads.push(ActiveOnLoad {
                            module: mod_atom,
                            mod_id,
                            owner,
                            requester: OnLoadRequester::Autoload,
                        });
                        owner_pid = Some(owner);
                    })
            } else {
                pass.working_mut()
                    .load_with_origin(module, Some(origin))
                    .map(drop)
            };
            if installed.is_err() {
                pass.working.mark_autoload_failed(mod_atom);
            }
        }
        let active_id = pass.working.active_id_of(mod_atom);
        pass.events.push(CodeEvent {
            kind: CodeEventKind::Autoload,
            mod_atom,
            mod_id: active_id.or_else(|| pass.working.pending_id_of(mod_atom)),
            owner_pid,
            moved_to_on_load: active_id.is_none() && pass.working.has_pending_on_load(mod_atom),
        });
        all_settled.extend(pass.publish(coord, &state));
        drop(source_unchanged);
    }

    all_settled.extend(pass.publish(coord, &state));
    drop(state);
    shard.refresh_code_view();
    for (mod_atom, move_to_on_load) in local_autoload_wakes {
        shard.wake_autoload_waiters(mod_atom, move_to_on_load);
    }
    all_settled
}

/// `parse_bif_timer_options`: a proper list of `{abs, Bool}`; returns the last `abs`.
fn parse_bif_timer_abs(env: &InterpTurnEnv<'_, '_>, opts: RawWord) -> Option<bool> {
    let abs_atom = env.atoms?.intern("abs");
    let mut abs = false;
    for opt in unpack_proper_list(env.heap, opts)? {
        let [key, value] = tuple2_elements(env.heap, opt)?;
        if key.as_atom() != Some(abs_atom) {
            return None;
        }
        abs = if value == RawWord::atom(ATOM_TRUE) {
            true
        } else if value == RawWord::atom(ATOM_FALSE) {
            false
        } else {
            return None;
        };
    }
    Some(abs)
}

/// `erts_internal:suspend_process/2` (`erts_internal_suspend_process_2`, `erl_process.c`).
/// Answers `true`/`false`, the atoms `badarg`/`badopt`, or a reference the
/// `erlang:suspend_process/1,2` wrapper then receives `{Ref, Result}` on.
fn eval_erts_internal_suspend_process(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    atoms: &AtomTable,
) -> RawWord {
    let target = env.regs[0];
    let opts = env.regs[1];
    let badarg = RawWord::atom(ATOM_BADARG);
    if target == env.self_pid || target.as_pid().is_none() {
        return badarg;
    }
    let unless_suspending_a = atoms.intern("unless_suspending");
    let asynchronous_a = atoms.intern("asynchronous");
    let mut unless_suspending = false;
    let mut async_req = false;
    let mut reply_tag: Option<RawWord> = None;
    let Some(items) = unpack_proper_list(env.heap, opts) else {
        return RawWord::atom(atoms.intern("badopt"));
    };
    for item in items {
        if item.as_atom() == Some(unless_suspending_a) {
            unless_suspending = true;
        } else if item.as_atom() == Some(asynchronous_a) {
            async_req = true;
        } else if let Some([tag_key, tag]) = tuple2_elements(env.heap, item)
            && tag_key.as_atom() == Some(asynchronous_a)
        {
            async_req = true;
            reply_tag = Some(tag);
        } else {
            return RawWord::atom(atoms.intern("badopt"));
        }
    }

    let cold = ensure_cold_state(env.cold_suspended);
    let existing = cold.suspendees.iter().position(|&(p, _)| p == target);
    let (suspend, mut res, mut sync) = match (unless_suspending, existing) {
        (false, Some(pos)) => {
            let count = &mut cold.suspendees[pos].1;
            if *count & !SUSPEND_HOLD_ACTIVE == !SUSPEND_HOLD_ACTIVE {
                return RawWord::atom(atoms.intern("system_limit"));
            }
            *count += 1;
            (false, RawWord::atom(ATOM_TRUE), !async_req)
        }
        (true, Some(_)) => (false, RawWord::atom(ATOM_FALSE), !async_req),
        (_, None) => {
            cold.suspendees.push((target, 1));
            (true, RawWord::atom(ATOM_TRUE), false)
        }
    };
    if suspend {
        if kctx.dir.is_alive(target) {
            kctx.events.push(KernelTurnEvent::TargetRequest {
                target,
                signal: SignalEnvelope::Suspend(SuspendSignal::Monitor {
                    suspender: env.self_pid,
                }),
                dead_reply: None,
            });
            sync = !async_req;
        } else {
            cold.suspendees.retain(|&(p, _)| p != target);
            if !async_req {
                res = badarg;
            }
        }
    }
    let mut reply_res = None;
    if sync {
        reply_res = res.as_atom();
        let ref_id = alloc_kernel_ref_id();
        let ref_w = alloc_local_ref_gc(env, ref_id);
        reply_tag = Some(ref_w);
        res = ref_w;
    }
    if let Some(tag) = reply_tag {
        env.saved_words.push(res);
        let tag_det = DetachedTerm::from_owner(env.heap, tag);
        res = env.saved_words.pop().unwrap_or(res);
        // `erts_proc_sig_send_sync_suspend`: an asynchronous request answers
        // `suspended` / `not_suspended`, and `badarg` if the target is gone; a
        // synchronous one answers its result, `internal_error`, or `exited`.
        // A target already gone answers the other way round when it is merely
        // exiting (`sync_suspend_reply`): `exited` async, `badarg` sync.
        let (suspended_reply, other_reply, dead_reply, exiting_reply) = match reply_res {
            Some(r) => (
                r,
                atoms.intern("internal_error"),
                atoms.intern("exited"),
                ATOM_BADARG,
            ),
            None => (
                atoms.intern("suspended"),
                atoms.intern("not_suspended"),
                ATOM_BADARG,
                atoms.intern("exited"),
            ),
        };
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target,
            signal: SignalEnvelope::Suspend(SuspendSignal::Sync {
                requester: env.self_pid,
                tag: tag_det.clone(),
                suspended_reply,
                other_reply,
                exiting_reply,
            }),
            dead_reply: Some((tag_det, dead_reply)),
        });
    }
    res
}

/// `erlang:resume_process/1` (`resume_process_1`, `erl_process.c`).
fn eval_resume_process_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let target = env.regs[0];
    let entry = env.cold_suspended.as_mut().and_then(|cold| {
        let pos = cold.suspendees.iter().position(|&(p, _)| p == target)?;
        cold.suspendees[pos].1 -= 1;
        if cold.suspendees[pos].1 & !SUSPEND_HOLD_ACTIVE == 0 {
            cold.suspendees.swap_remove(pos);
            Some(true)
        } else {
            Some(false)
        }
    });
    let Some(released) = entry.filter(|_| target != env.self_pid) else {
        let erl_a = env.atoms.map_or(0, |a| a.intern("erlang"));
        let fun_a = env.atoms.map_or(0, |a| a.intern("resume_process"));
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            fun_a,
            &[target],
            Some("erl_erts_errors"),
        ));
    };
    if released {
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target,
            signal: SignalEnvelope::Suspend(SuspendSignal::Demonitor {
                suspender: env.self_pid,
            }),
            dead_reply: None,
        });
    }
    Ok(RawWord::atom(ATOM_TRUE))
}

/// `erts_internal:process_display/2` (`erts_internal_process_display_2`,
/// `erl_bif_info.c`): `badopt` unless `backtrace`, an immediate dump for the caller,
/// and a reference answered with `{Ref, true | badarg}` for another process.
fn eval_erts_internal_process_display(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    atoms: &AtomTable,
    pc: usize,
) -> RawWord {
    let target = env.regs[0];
    if env.regs[1].as_atom() != Some(atoms.intern("backtrace")) {
        return RawWord::atom(atoms.intern("badopt"));
    }
    if target == env.self_pid {
        let empty_frames: &[dreamvm_core_actor::ParkedActivation] = &[];
        let caller_frames = env
            .cold_suspended
            .as_deref()
            .map_or(empty_frames, |c| &c.caller_frames);
        let dump = crate::backtrace::render_backtrace_with_caller_frames(
            Some(&crate::backtrace::StackView {
                module: env.module,
                pc: pc as u32,
                call_frames: env.call_frames,
                saved_words: env.saved_words,
            }),
            caller_frames,
            env.code_server,
            env.heap,
            atoms,
        );
        eprint!("{dump}");
        return RawWord::atom(ATOM_TRUE);
    }
    if target.as_pid().is_none() || !kctx.dir.is_alive(target) {
        return RawWord::atom(ATOM_BADARG);
    }
    let ref_w = alloc_local_ref_gc(env, alloc_kernel_ref_id());
    let tag = DetachedTerm::from_owner(env.heap, ref_w);
    kctx.events.push(KernelTurnEvent::TargetRequest {
        target,
        signal: SignalEnvelope::DisplayBacktrace {
            requester: env.self_pid,
            tag: tag.clone(),
        },
        dead_reply: Some((tag, ATOM_BADARG)),
    });
    ref_w
}

/// The two elements of a 2-tuple, or `None` for any other term.
pub(crate) fn tuple2_elements(heap: &RegionOwner, w: RawWord) -> Option<[RawWord; 2]> {
    if w.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(w, |read, bw| {
        if read.tuple_arity(bw)? != 2 {
            return None;
        }
        Some([
            read.tuple_element_1based(bw, 1)?.raw(),
            read.tuple_element_1based(bw, 2)?.raw(),
        ])
    })
    .flatten()
}

/// Emits the `'receive'` trace event for a message signal about to enter the queue
/// of a receive-traced process. An alias reply is traced only when its alias is
/// still active, since an inactive one never reaches the queue.
/// Sends a trace message from `tracee` to `tracer`: a process gets it as a
/// message, a port as the external-term-format command `erl_tracer` writes to
/// a tracer port (`erl_tracer_nif.c`).
/// Writes the turn's queued trace messages for the tracer port `port` now,
/// keeping the turn's other events queued in order. See
/// [`crate::trace_ops::before_port_signal`].
pub(crate) fn deliver_queued_port_traces(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    port: RawWord,
) {
    let queued = |e: &KernelTurnEvent| matches!(e, KernelTurnEvent::TraceDeliver { tracer, .. } if *tracer == port);
    if !kctx.events.iter().any(queued) {
        return;
    }
    let (Some(code_server), Some(atoms)) = (env.code_server, env.atoms) else {
        return;
    };
    for event in std::mem::take(kctx.events) {
        match event {
            KernelTurnEvent::TraceDeliver {
                tracer,
                payload,
                has_scheduler_id,
            } if tracer == port => {
                send_trace_with_sched(
                    kctx.dir,
                    code_server,
                    atoms,
                    tracer,
                    env.self_pid,
                    payload,
                    has_scheduler_id,
                );
            }
            other => kctx.events.push(other),
        }
    }
}

/// Sends the turn's queued trace messages to process tracers now, so that a
/// port's next ones to them need not be queued either
/// ([`crate::trace_ops::TurnPortTraces`]). A tracer the turn also signals
/// otherwise, or may through an alias, keeps all of it queued in order.
fn deliver_queued_process_traces(env: &InterpTurnEnv<'_, '_>, kctx: &mut KernelTurnCtx<'_>) {
    let to_process = |e: &KernelTurnEvent| matches!(e, KernelTurnEvent::TraceDeliver { tracer, .. } if tracer.as_pid().is_some());
    if !kctx.events.iter().any(to_process) || kctx.events.iter().any(|e| e.target().is_none()) {
        return;
    }
    let signalled: Vec<RawWord> = kctx
        .events
        .iter()
        .filter(|e| !to_process(e))
        .filter_map(KernelTurnEvent::target)
        .collect();
    for event in std::mem::take(kctx.events) {
        match event {
            KernelTurnEvent::TraceDeliver {
                tracer, payload, ..
            } if tracer.as_pid().is_some() && !signalled.contains(&tracer) => {
                let message = SignalEnvelope::Message {
                    from: env.self_pid,
                    payload,
                };
                let _ = kctx.dir.send_signal(tracer, message);
            }
            other => kctx.events.push(other),
        }
    }
}

/// Records tracers a process took by inheritance (`set_on_spawn`,
/// `set_on_link`, `trace(new_processes, ...)`), which `trace/3`'s one-tracer
/// rule then sees like the ones it set (`start_trace`, erl_bif_trace.c).
fn note_inherited_tracers(
    dir: &PidSlotDirectory,
    tracee: RawWord,
    inherited: &[dreamvm_core_actor::InheritedTracer],
) {
    if inherited.is_empty() {
        return;
    }
    let mut registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
    for t in inherited {
        registry.note_tracee(t.session, tracee, true, t.flags, t.tracer);
    }
}

pub(crate) fn send_trace(
    dir: &PidSlotDirectory,
    code_server: &CodeServer,
    atoms: &AtomTable,
    tracer: RawWord,
    tracee: RawWord,
    payload: DetachedTerm,
) {
    send_trace_with_sched(dir, code_server, atoms, tracer, tracee, payload, None);
}

pub(crate) fn send_trace_with_sched(
    dir: &PidSlotDirectory,
    code_server: &CodeServer,
    atoms: &AtomTable,
    tracer: RawWord,
    tracee: RawWord,
    payload: DetachedTerm,
    has_scheduler_id: Option<bool>,
) {
    if dreamvm_core_actor::trace_registry::is_module_tracer(tracer) {
        crate::tracer_module::deliver(
            dir,
            code_server,
            atoms,
            tracer,
            tracee,
            &payload,
            has_scheduler_id,
        );
    } else if tracer.as_port().is_some() {
        write_trace_to_port(dir, code_server, atoms, tracer, tracee, &payload);
    } else {
        let _ = dir.send_signal(
            tracer,
            SignalEnvelope::Message {
                from: tracee,
                payload,
            },
        );
    }
}

fn write_trace_to_port(
    dir: &PidSlotDirectory,
    code_server: &CodeServer,
    atoms: &AtomTable,
    port: RawWord,
    tracee: RawWord,
    payload: &DetachedTerm,
) {
    let Some(subs) = dir.subsystems() else {
        return;
    };
    if let Some(bytes) = crate::beam_ops::encode_trace_message(code_server, atoms, payload, tracee)
    {
        // Trace delivery is best effort and never parks the tracee: a busy or refusing
        // tracer port drops the message, as OTP's trace NIF drops one its port refuses.
        // A tracer port's own trace events would trace the tracing itself.
        let flags = dreamvm_core_actor::io_port_driver::PORT_CMD_FLAG_NOSUSPEND;
        let _ = subs.port_command(port, tracee, Some(&bytes), flags, &mut Vec::new());
    }
}

/// `getting_linked` and `getting_unlinked` (`erl_proc_sig_queue.c`): a process
/// traced with `procs` reports a link signal that makes a new link, and an
/// unlink or a linked exit it survives that removes one.
fn trace_link_signal(
    actor: &mut Actor,
    sig: &SignalEnvelope,
    dir: &PidSlotDirectory,
    code_server: &CodeServer,
    atoms: &AtomTable,
) {
    let linked = |from: &RawWord| actor.exec.links.contains(from);
    let (what, other) = match sig {
        SignalEnvelope::ProcTrace { what, name } => (
            atoms.resolve(*what).unwrap_or_default(),
            RawWord::atom(*name),
        ),
        SignalEnvelope::Link { from } if !linked(from) => ("getting_linked".into(), *from),
        SignalEnvelope::Unlink { from, .. } if linked(from) => ("getting_unlinked".into(), *from),
        SignalEnvelope::Exit {
            from,
            reason,
            linked: true,
            direct_kill: false,
            ..
        } if linked(from) && (actor.hot.trap_exit || reason.as_atom() == Some(ATOM_NORMAL)) => {
            ("getting_unlinked".into(), *from)
        }
        _ => return,
    };
    let Some(cold) = actor.exec.cold_suspended.as_ref() else {
        return;
    };
    let pid = actor.hot.pid;
    let tracers: Vec<_> =
        dreamvm_core_actor::tracers_with(cold, dreamvm_core_actor::actor_trace_flags::TF_PROCS)
            .filter(|&(_, _, tracer)| tracer != pid)
            .collect();
    let what_w = RawWord::atom(atoms.intern(&what));
    let mut owner = RegionOwner::with_capacity(8, 0);
    for (_, tflags, tracer) in tracers {
        let payload = crate::trace_ops::build_trace_detached_on_owner(
            &mut owner,
            atoms,
            pid,
            tflags,
            &[what_w, other],
        );
        let has_sched = (tflags & dreamvm_core_actor::actor_trace_flags::TF_SCHED_NO) != 0;
        send_trace_with_sched(
            dir,
            code_server,
            atoms,
            tracer,
            pid,
            payload,
            Some(has_sched),
        );
    }
}

/// Queues the `receive` trace of a message `sig` delivers, for
/// [`flush_receive_traces`] to send once the process is scheduled in.
fn queue_receive_trace(actor: &mut Actor, sig: &SignalEnvelope) {
    let (sender, payload) = match sig {
        SignalEnvelope::Message { from, payload }
        | SignalEnvelope::TracedMessage { from, payload, .. }
        | SignalEnvelope::CausalMessage { from, payload, .. } => (*from, payload),
        SignalEnvelope::AliasReply {
            from,
            alias_ref,
            payload,
            ..
        }
        | SignalEnvelope::CausalAliasReply {
            from,
            alias_ref,
            payload,
            ..
        } if actor
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.active_aliases.contains(alias_ref)) =>
        {
            (*from, payload)
        }
        _ => return,
    };
    ensure_cold_state(&mut actor.exec.cold_suspended)
        .pending_receive_traces
        .push((sender, payload.clone()));
}

/// Sends the `receive` traces of the messages queued while the process was not
/// scheduled, now that it is (`handle_msg_tracing`, erl_proc_sig_queue.c).
fn flush_receive_traces(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    code_server: &CodeServer,
    atoms: &AtomTable,
) {
    let Some(cold) = actor.exec.cold_suspended.as_deref_mut() else {
        return;
    };
    if cold.pending_receive_traces.is_empty() {
        return;
    }
    let pending = core::mem::replace(
        &mut cold.pending_receive_traces,
        Vec::new_in(OriginAlloc::new()),
    );
    let pid = actor.hot.pid;
    for (sender, payload) in pending {
        let msg_w = payload.materialize_into(&mut actor.exec.heap);
        let event = crate::trace_ops::build_receive_trace(
            &mut actor.exec.heap,
            actor.exec.cold_suspended.as_deref(),
            atoms,
            dir,
            &[],
            pid,
            sender,
            msg_w,
        );
        for (tracer, det, has_sched) in event {
            send_trace_with_sched(dir, code_server, atoms, tracer, pid, det, Some(has_sched));
        }
    }
    actor.hot.young_top = actor.exec.heap.young_used() as u32;
}

/// Builds the proper list of `elems` on `heap`'s young generation.
fn alloc_list(heap: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    let mut list = RawWord::nil();
    for &head in elems.iter().rev() {
        let idx = heap.alloc_young(2);
        heap.young[idx] = head;
        heap.young[idx + 1] = list;
        list = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
    }
    list
}

/// The detached list of `args`, for a spawn the VM itself makes.
fn detached_list(args: &[DetachedTerm], code_server: &CodeServer) -> DetachedTerm {
    let mut heap = RegionOwner::with_literals(64, 0, code_server.global_literals());
    let words: Vec<RawWord> = args.iter().map(|a| a.materialize_into(&mut heap)).collect();
    let list = alloc_list(&mut heap, &words);
    DetachedTerm::from_owner_sharing_literals(&mut heap, list)
}

/// Bills what the collections and literal-copying tasks handled since the
/// process last ran cost to a slice of `budget`. Returns the reductions left
/// and those billed past the slice.
fn bill_between_turns(actor: &mut Actor, budget: u32) -> (u32, u64) {
    let collections = core::mem::take(&mut actor.exec.gc_reductions);
    // Collection work above the slice lands in overdraft with the literal
    // copies instead of disappearing with the taken counter.
    let collection_over = collections.saturating_sub(budget);
    let left = budget.saturating_sub(collections);
    let copies = actor
        .exec
        .cold_suspended
        .as_mut()
        .map_or(0, |cold| core::mem::take(&mut cold.literal_copy_reds));
    (
        left.saturating_sub(copies),
        u64::from(collection_over) + u64::from(copies.saturating_sub(left)),
    )
}

/// A `process_info` request a target answers between its turns.
struct ProcessInfoAsk {
    requester: RawWord,
    items: DetachedTerm,
    arity: u8,
}

/// The scheduler state a process borrows to handle a signal between its turns.
struct SignalScope<'s> {
    xregs: &'s mut XRegFile,
    fregs: &'s mut [f64; NUM_F_REGS],
    code_server: &'s CodeServer,
    atoms: &'s AtomTable,
    dir: &'s PidSlotDirectory,
    timer_wheel: &'s mut LocalTimerWheel,
    outbox: &'s mut Vec<OutboundMsg>,
    young_cap: usize,
    old_cap: usize,
}

/// Runs `f` over a BEAM process's own state between its turns, as OTP's signal
/// handler runs on the process. Its registers, stack, and position are left as they
/// were; the kernel events `f` produces are returned with its result.
fn with_signal_env<R>(
    actor: &mut Actor,
    scope: &mut SignalScope<'_>,
    f: impl FnOnce(&mut InterpTurnEnv<'_, '_>, &mut KernelTurnCtx<'_>) -> R,
) -> Option<(R, Vec<KernelTurnEvent>)> {
    let pid = actor.hot.pid;
    let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
        return None;
    };
    let x_window = scope.xregs.load(&actor.hot.x, &actor.exec.x_ext);
    let active_mod: &CodeModule = scope
        .code_server
        .get_by_id(beam.active_mod_id)
        .unwrap_or(&beam.module);
    let mut active_id = beam.active_mod_id;
    let mut events = Vec::new();
    let (out, x_window) = {
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: pid,
            regs: scope.xregs.regs(),
            x_window,
            fregs: scope.fregs,
            pc: &mut actor.hot.pc,
            reductions_left: &mut actor.hot.reds,
            msg_head: &mut actor.hot.msg_head,
            save_cursor: &mut actor.hot.save_cursor,
            heap: &mut actor.exec.heap,
            gc_reductions: &mut actor.exec.gc_reductions,
            mailbox: &mut actor.exec.mailbox,
            cold_suspended: &mut actor.exec.cold_suspended,
            call_frames: &mut beam.call_frames,
            catch_frames: &mut beam.catch_frames,
            saved_words: &mut beam.saved_words,
            young_stack_watermark: &mut beam.young_stack_watermark,
            ic_table: &mut beam.ic_table,
            module: active_mod,
            active_mod_id: &mut active_id,
            code_server: Some(scope.code_server),
            atoms: Some(scope.atoms),
            timer_wheel: scope.timer_wheel,
            outbox: scope.outbox,
        };
        let mut kctx = KernelTurnCtx {
            dir: scope.dir,
            gates: &mut actor.hot.gates,
            trap_exit: &mut actor.hot.trap_exit,
            links: &mut actor.exec.links,
            monitored_by: &actor.exec.monitors,
            events: &mut events,
            terminate_self: None,
            default_young_cap: scope.young_cap,
            default_old_cap: scope.old_cap,
            total_reds_base: actor.hot.total_reds,
            turn_budget: 0,
            answering_for_rust_home: false,
        };
        let out = f(&mut env, &mut kctx);
        (out, env.x_window)
    };
    scope
        .xregs
        .save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
    Some((out, events))
}

/// Evaluates another process's `process_info` request against this BEAM process's
/// own state, as its signal handler does in OTP, and replies `{ok, Result}` or
/// `badarg`.
fn answer_process_info(
    actor: &mut Actor,
    ask: ProcessInfoAsk,
    mut scope: SignalScope<'_>,
    rust_home: bool,
) {
    // Between turns the process is not running: report what OTP's signal handler sees. A
    // sender parked on a busy port is suspended, as OTP suspends it until the port drains.
    let parked_on_port = actor
        .exec
        .cold_suspended
        .as_ref()
        .is_some_and(|c| c.parked_on_busy_port);
    let self_status = match actor.hot.status {
        ActorStatus::Suspended => "suspended",
        _ if parked_on_port => "suspended",
        ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::WaitingNative => {
            "waiting"
        }
        _ => "runnable",
    };
    if !matches!(actor.exec.home, ExecutionHome::Beam(_)) {
        return;
    }
    let active_native_mfa = rust_home.then(|| {
        actor
            .exec
            .cold_suspended
            .as_deref()
            .and_then(|c| match c.caller_frames.last() {
                Some(dreamvm_core_actor::ParkedActivation::Beam(b)) => Some(b.call_site.callee_mfa),
                _ => None,
            })
            .unwrap_or_else(|| {
                let m = scope.atoms.intern("dreamvm_native");
                let f = scope
                    .dir
                    .native_type_name(actor.hot.pid)
                    .unwrap_or_else(|| scope.atoms.intern("async"));
                (m, f, 0)
            })
    });
    // OTP builds the reply off the target's heap (`handle_process_info`,
    // erl_proc_sig_queue.c): here building it must not collect the target, so its
    // allocations go to heap fragments, discarded once the reply is detached.
    let pid = actor.hot.pid;
    let pc = actor.hot.pc as usize;
    let mark = actor.exec.heap.young_mark();
    let had_cold = actor.exec.cold_suspended.is_some();
    let gc_was_delayed = core::mem::replace(
        &mut ensure_cold_state(&mut actor.exec.cold_suspended).gc_delayed,
        true,
    );
    let items_w = ask.items.materialize_into(&mut actor.exec.heap);
    let reply = with_signal_env(actor, &mut scope, |env, kctx| {
        kctx.answering_for_rust_home = rust_home;
        let result = if ask.arity == TRACE_INFO_ASK {
            crate::trace_ops::answer_trace_info(env, kctx.dir, items_w)
        } else if ask.arity == DEBUGGER_INSPECT_ASK {
            crate::erl_debugger::answer_inspection(
                env,
                items_w,
                self_status == "suspended",
                active_native_mfa,
            )
        } else if ask.arity == SHADOW_STACK_INSPECT_ASK {
            Some(crate::dream_debug::build_shadow_stack_map(
                env,
                (*kctx.gates & gate_bits::SHADOW_STACK) != 0,
            ))
        } else if ask.arity == LINEAGE_INSPECT_ASK {
            Some(crate::dream_debug::build_lineage_map(
                env,
                (*kctx.gates & gate_bits::STATE_LINEAGE) != 0,
            ))
        } else if ask.arity == CAUSAL_CONTEXT_INSPECT_ASK {
            Some(crate::dream_debug::build_process_context_info_reply(
                env, kctx,
            ))
        } else if ask.arity == SET_SAVE_CALLS_ASK {
            items_w
                .as_small()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|&n| n <= 10_000)
                .map(|depth| {
                    let cold = ensure_cold_state(env.cold_suspended);
                    let prev = set_save_calls_depth(cold, depth);
                    update_jit_exclude_gate(kctx.gates, Some(cold));
                    RawWord::small(i64::from(prev))
                })
        } else {
            compute_process_info(env, kctx, pc, 0, pid, ask.arity, items_w, self_status)
        };
        match result {
            Some(r) => {
                let tup = alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), r]);
                DetachedTerm::from_owner(env.heap, tup)
            }
            None => DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
        }
    })
    .map_or(
        DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
        |(reply, _)| reply,
    );
    if let Some(cold) = actor.exec.cold_suspended.as_mut() {
        cold.gc_delayed = gc_was_delayed;
    }
    if !had_cold
        && actor
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|cold| cold.save_calls == 0)
    {
        actor.exec.cold_suspended = None;
    }
    actor.exec.heap.rewind_young(mark);
    let _ = scope.dir.send_signal(
        ask.requester,
        SignalEnvelope::ProcessInfoReply { result: reply },
    );
}

/// Answers another process's `process_info/1,2` of this Rust home between its
/// turns, from its own links, monitors, dictionary, mailbox, group leader and
/// flags, as a BEAM process's signal handler does. The answer is built through
/// a placeholder BEAM home that runs nothing (the one a same-pid apply uses), and
/// the Rust home is restored before its next turn.
fn answer_rust_home_process_info(actor: &mut Actor, ask: ProcessInfoAsk, scope: SignalScope<'_>) {
    let module = Arc::new(CodeModule::new_ext_call_trampoline(
        dreamvm_core_word::ATOM_ERLANG,
        ATOM_UNDEFINED,
        0,
    ));
    let mut ic_table = Vec::with_capacity_in(module.ic_count, OriginAlloc::new());
    ic_table.resize(module.ic_count, 0u32);
    let placeholder = ExecutionHome::Beam(dreamvm_core_actor::BeamHome {
        module,
        active_mod_id: u32::MAX,
        initial_slack_compacted: true,
        ic_table,
        call_frames: Vec::new_in(OriginAlloc::new()),
        catch_frames: Vec::new_in(OriginAlloc::new()),
        saved_words: Vec::new_in(OriginAlloc::new()),
        young_stack_watermark: 0,
    });
    let rust_home = core::mem::replace(&mut actor.exec.home, placeholder);
    answer_process_info(actor, ask, scope, true);
    actor.exec.home = rust_home;
}

/// Answers a copy-literals request between this BEAM process's turns, as OTP's
/// `handle_cla` (erl_proc_sig_queue.c) and `ERTS_PSTT_CLA` system task
/// (erl_process.c) do, then replies to `requester`. Returns `false` when the
/// copy-literals collection found the process over its `max_heap_size` with `kill`
/// set, so it must exit `killed` (`erts_garbage_collect_literals`).
fn answer_copy_literals(
    actor: &mut Actor,
    requester: RawWord,
    phase: CopyLiteralsPhase,
    request: CopyLiteralsRequest,
    mut scope: SignalScope<'_>,
) -> (bool, Vec<KernelTurnEvent>) {
    let pid = actor.hot.pid;
    let dir = scope.dir;
    let pool = scope.code_server.literal_pool();
    let off_heap_queue = actor
        .exec
        .cold_suspended
        .as_ref()
        .is_some_and(|c| c.off_heap_message_queue);
    let CopyLiteralsRequest { replies, area, .. } = request;
    let (reply, survived, events) = match area {
        None => (replies.ok, true, Vec::new()),
        Some(area) => {
            let answered = with_signal_env(actor, &mut scope, |env, kctx| {
                clear_x_regs_at_wait(env);
                let needs_gc = |env: &mut InterpTurnEnv<'_, '_>| {
                    let roots = GcRoots::gather(env);
                    env.heap.references_literal_area(&roots.words, &area)
                };
                let answer = match phase {
                    CopyLiteralsPhase::Init => {
                        copy_unread_message_literals(env, &area, off_heap_queue);
                        if copy_literals_check_reds(env) > CONTEXT_REDS {
                            (replies.check_gc, Some(0))
                        } else if needs_gc(env) {
                            (replies.need_gc, Some(0))
                        } else {
                            (replies.ok, Some(0))
                        }
                    }
                    CopyLiteralsPhase::CheckGc if !needs_gc(env) => (replies.ok, Some(0)),
                    CopyLiteralsPhase::CheckGc | CopyLiteralsPhase::NeedGc => {
                        let mut copied = None;
                        crate::trace_ops::run_gc_with_trace(env, Some(kctx), |e| {
                            copied = crate::interp::gc_copy_literal_area(e, &area);
                        });
                        (replies.ok, copied)
                    }
                };
                // Nothing here names a freed range now, so the newest snapshot is safe.
                // It leaves the active area's carriers to the pool, which keeps them
                // until the area is freed, so a process that stays parked after
                // answering holds none of them then.
                env.heap.refresh_literals(pool);
                answer
            });
            // The caller routes only BEAM homes here, and `with_signal_env` answers
            // `None` only for any other home.
            let ((reply, copied), events) = answered
                .expect("copy-literals requests reach answer_copy_literals only for BEAM homes");
            let survived = copied.is_some();
            if let Some(reds) = copied {
                let cold = actor.cold_mut();
                cold.literal_copy_reds = cold.literal_copy_reds.saturating_add(reds);
            }
            (reply, survived, events)
        }
    };
    // The next turn starts from the hot copy of the heap's bounds.
    actor.hot.young_top = actor.exec.heap.young_used() as u32;
    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
    // A killed process still answers: its exit releases what it held.
    let _ = dir.send_signal(
        requester,
        SignalEnvelope::Message {
            from: pid,
            payload: reply,
        },
    );
    (survived, events)
}

/// Clears the X registers of a process waiting in `receive`. OTP's `wait` and
/// `wait_timeout` leave no register live (`c_p->arity = 0`, msg_instrs.tab), so a
/// collection between its turns roots none; the `loop_rec` it resumes at reloads `X0`.
/// A `wait_timeout` that names its timeout in an X register reads it again when a
/// message does not match, so that register is kept.
fn clear_x_regs_at_wait(env: &mut InterpTurnEnv<'_, '_>) {
    let Some(insn) = env.module.insns.get(*env.pc as usize) else {
        return;
    };
    let op = insn.op_byte();
    let kept = if op == dreamvm_core_code::Opcode::BLoopRec as u8 {
        None
    } else if op == dreamvm_core_code::Opcode::BWaitTimeout as u8 {
        let timeout = insn.op_a16();
        (timeout.kind() == dreamvm_core_code::Op16::KIND_X).then(|| timeout.payload_u16() as usize)
    } else {
        return;
    };
    let window = env.x_window.min(env.regs.len());
    for (idx, reg) in env.regs[..window].iter_mut().enumerate() {
        if Some(idx) != kept {
            *reg = RawWord::nil();
        }
    }
}

/// The unread messages' part of `handle_cla`. An on-heap queue's messages live on the
/// heap, where the copy-literals collection copies what they name, except a message
/// that is a literal itself, which gets a flat copy of its own; each off-heap queue
/// message gets flat copies of every reference it holds. OTP puts the copies in a new
/// heap fragment of the message ([`RegionOwner::copy_message_literals`]).
fn copy_unread_message_literals(
    env: &mut InterpTurnEnv<'_, '_>,
    area: &ActiveLiteralArea,
    off_heap_queue: bool,
) {
    let mut roots = GcRoots::gather(env);
    let mut changed = false;
    for entry in roots.mailbox_mut() {
        let copy = if off_heap_queue || area.contains(*entry) {
            env.heap.copy_message_literals(*entry, area)
        } else {
            *entry
        };
        changed |= copy != *entry;
        *entry = copy;
    }
    if changed {
        roots.scatter(env);
    }
}

/// The reductions OTP estimates a copy-literals check of this process costs
/// (`erts_check_copy_literals_gc_need_max_reds`): above `CONTEXT_REDS`, the check
/// is left to a `check_gc` request.
fn copy_literals_check_reds(env: &InterpTurnEnv<'_, '_>) -> usize {
    let dict_words = 2 * env.heap.process_dict_slice().len();
    let words = 1
        + env.saved_words.len()
        + env.call_frames.len()
        + env.heap.young_top
        + env.heap.old_top
        + dict_words;
    (words - 1) / CLA_SCAN_WORDS_PER_RED + 1
}

/// `process_info(Pid, initial_call)`: the `{M, F, A}` the process was spawned
/// with, or `{erlang, apply, 2}` for one started from a fun or by the VM.
fn initial_call_word(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &PidSlotDirectory,
    pid: RawWord,
    atoms: &AtomTable,
) -> RawWord {
    let (m, f, a) = dir
        .slot_for_pid(pid)
        .and_then(|slot| slot.initial_call())
        .unwrap_or_else(|| (atoms.intern("erlang"), atoms.intern("apply"), 2));
    alloc_tuple_gc(
        env,
        &[
            RawWord::atom(m),
            RawWord::atom(f),
            RawWord::small(i64::from(a)),
        ],
    )
}

/// Runs another process's `garbage_collect` request on this BEAM process between its
/// turns, as OTP's system task does (`erts_proc_sys_task`, erl_process.c), with the
/// collection sizing, trace events and `max_heap_size` check of its own collections.
/// Returns the words reclaimed, whether `max_heap_size` killed the process, and the
/// trace events to deliver.
/// What a collection another process requested leaves for after the signal batch, in the
/// order OTP's system task performs it: the collection's trace events, then its reply to
/// `(requester, from, payload)`.
struct GcRequestWork {
    events: Vec<KernelTurnEvent>,
    reply: Option<(RawWord, RawWord, DetachedTerm)>,
}

fn collect_on_request(
    actor: &mut Actor,
    major: bool,
    mut scope: SignalScope<'_>,
) -> Option<(usize, bool, Vec<KernelTurnEvent>)> {
    let ((reclaimed, killed), events) = with_signal_env(actor, &mut scope, |env, kctx| {
        clear_x_regs_at_wait(env);
        let before = env.heap.young_top + env.heap.old_top;
        crate::trace_ops::run_gc_with_trace(env, Some(kctx), |e| {
            crate::interp::gc_on_request(e, major);
        });
        let after = env.heap.young_top + env.heap.old_top;
        (before.saturating_sub(after), exceeds_max_heap_kill(env))
    })?;
    Some((reclaimed, killed, events))
}

/// Writes a scheduled process's stack dump for `process_display/2`.
fn display_backtrace_of(actor: &Actor, code_server: &CodeServer, atoms: &AtomTable) {
    let empty_frames: &[dreamvm_core_actor::ParkedActivation] = &[];
    let caller_frames = actor
        .exec
        .cold_suspended
        .as_deref()
        .map_or(empty_frames, |c| &c.caller_frames);
    let top_view = match &actor.exec.home {
        ExecutionHome::Beam(beam) => {
            let module = code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            Some(crate::backtrace::StackView {
                module,
                pc: actor.hot.pc,
                call_frames: &beam.call_frames,
                saved_words: &beam.saved_words,
            })
        }
        _ => None,
    };
    let dump = crate::backtrace::render_backtrace_with_caller_frames(
        top_view.as_ref(),
        caller_frames,
        Some(code_server),
        &actor.exec.heap,
        atoms,
    );
    eprint!("{dump}");
}

#[cfg(test)]
mod spawn_thread_refusal_tests {
    use super::*;

    /// A thread-spawn the tier pool refuses never publishes an actor or an
    /// exit, so its pid rolls back without leaving an exit-result watch.
    #[test]
    fn refused_thread_spawn_leaves_no_exit_result_watch() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let pool =
            MultiSchedulerPool::new(1, Arc::new(CodeServer::new()), Arc::clone(&atoms), 4000);
        let tier = ThreadTierPool::new(1);
        let _held = tier
            .try_acquire()
            .expect("hold the tier pool's only permit");

        let watched_before = pool.results.lock().unwrap().watched.len();
        let refusal = pool.spawn_thread(&tier, Duration::ZERO, |_tctx: &mut ThreadCtx| {
            Ok(DetachedTerm::immediate(RawWord::nil()))
        });
        assert!(
            matches!(refusal, Err(SpawnRefusal::ThreadPoolExhausted)),
            "an exhausted tier pool must refuse the spawn"
        );
        assert_eq!(
            pool.results.lock().unwrap().watched.len(),
            watched_before,
            "a refused spawn must not leave a stale exit-result watch"
        );
    }
}

#[cfg(test)]
mod completed_record_tests {
    use super::*;
    use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
    use std::sync::atomic::AtomicBool;

    struct OnDrop<F: Fn()>(F);

    impl<F: Fn()> Drop for OnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    /// A discarded exit record whose reason owns the last reference to a
    /// resource runs that resource's destructor with the records unlocked.
    #[test]
    fn discarding_a_record_drops_it_outside_the_results_lock() {
        let sim = SimCluster::new(1, 0);
        let results = Arc::clone(&sim.results);
        let unlocked = Arc::new(AtomicBool::new(false));
        let resources = SharedColdResourceTable::new();
        let cold = {
            let results = Arc::clone(&results);
            let unlocked = Arc::clone(&unlocked);
            resources.alloc_resource_immediate_drop(OnDrop(move || {
                unlocked.store(results.try_lock().is_ok(), Ordering::SeqCst);
            }))
        };
        let mut owner = RegionOwner::with_capacity(64, 0);
        let (word, _) = owner
            .with_heap_mut(|heap| alloc_cold_handle_in_heap(heap, &cold))
            .unwrap();
        let reason = DetachedTerm::from_owner(&mut owner, word);
        drop((cold, owner));

        let pid = RawWord::local_pid(0, 0, 7);
        results.lock().unwrap().watch(pid);
        let kept = results.lock().unwrap().record(
            pid,
            CompletedActorRecord {
                normal_return: None,
                uncaught_exception: None,
                exit_reason: reason,
                total_reds: 0,
            },
            true,
        );
        assert!(kept.is_none(), "a watched pid keeps its record");

        sim.discard_completed_record(pid);
        assert!(
            unlocked.load(Ordering::SeqCst),
            "the resource destructor ran while the results lock was held"
        );
    }

    const ON_LOAD_OK: &[u8] = include_bytes!("../../dreamvm-test-support/fixtures/on_load_ok.beam");

    /// Neither a refused image nor a finished `on_load` function leaves a watch or a record.
    #[test]
    fn on_load_owners_leave_no_watch_or_record() {
        let mut sim = SimCluster::new(1, 0);
        let image = |sim: &SimCluster| {
            dreamvm_core_code::beam_loader::load_beam_module(ON_LOAD_OK, &sim.atoms).unwrap()
        };
        let module = image(&sim);
        let name = module.name_atom;
        let owner = sim.stage_beam_on_load(module).unwrap().expect("on_load");
        let second = image(&sim);
        assert!(matches!(
            sim.stage_beam_on_load(second),
            Err(CodeLoadError::OnLoadAlreadyPending)
        ));
        assert_eq!(sim.results.lock().unwrap().watched.len(), 1);
        sim.track_on_load(name, owner, OnLoadRequester::Autoload);
        sim.run_until_quiescent(1_000, 100);
        sim.service_code_traps();
        assert!(sim.code_server.get_active(name).is_some());
        let results = sim.results.lock().unwrap();
        assert!(results.watched.is_empty() && results.done.is_empty());
    }

    /// A process whose running generation is gone is in no known function, even when its
    /// entry image has one at that position.
    #[test]
    fn a_retired_generation_names_no_current_function() {
        let sim = SimCluster::new(1, 0);
        let module = Arc::new(
            dreamvm_core_code::beam_loader::load_beam_module(ON_LOAD_OK, &sim.atoms).unwrap(),
        );
        let entry_pc = module.on_load_entry_pc.unwrap();
        let mut actor = Actor::new_beam(RawWord::local_pid(0, 1, 1), module, 64, 0);
        actor.hot.pc = entry_pc;
        let mut current_in = |mod_id: u32| {
            if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                beam.active_mod_id = mod_id;
            }
            (
                current_mfa(&actor, &sim.code_server),
                never_ran(&actor, &sim.code_server),
            )
        };
        assert_eq!(current_in(7), (None, false));
        assert!(matches!(current_in(u32::MAX), (Some(_), true)));
    }
}

#[cfg(test)]
mod core_vm_hardening_tests {
    use super::*;
    use dreamvm_core_actor::io_port_driver::PortNotice;
    use dreamvm_core_actor::{
        AsyncActorBody, AsyncPoll, AsyncTurnCtx, CoreSubsystemHooks, MailboxQueue, TurnKind,
    };
    use dreamvm_core_code::{CallFrame, CodeModule, NUM_F_REGS};
    use dreamvm_core_heap::RegionOwner;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    struct WaitMsgBody {
        ret: i64,
    }

    impl AsyncActorBody for WaitMsgBody {
        fn poll_turn(&mut self, ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            if ctx.mailbox.unread_len(0) > 0 {
                AsyncPoll::Ready(RawWord::small(self.ret))
            } else {
                AsyncPoll::WaitRecv
            }
        }
    }

    struct ReadyBody {
        ret: i64,
    }

    impl AsyncActorBody for ReadyBody {
        fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            AsyncPoll::Ready(RawWord::small(self.ret))
        }
    }

    /// Two concurrent callers waiting on distinct watched PIDs must not clobber
    /// each other's wake target, and `Duration::MAX` must not overflow `Instant`.
    #[test]
    fn wait_for_target_or_halt_supports_concurrent_waiters_and_max_duration() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let pool = Arc::new(MultiSchedulerPool::new(
            2,
            Arc::new(CodeServer::new()),
            Arc::clone(&atoms),
            4000,
        ));
        let pid_a = pool.spawn_rust_async(Box::new(WaitMsgBody { ret: 11 }));
        let pid_b = pool.spawn_rust_async(Box::new(WaitMsgBody { ret: 22 }));
        let ready = Arc::new(std::sync::Barrier::new(3));

        let t_a = {
            let pool = Arc::clone(&pool);
            let ready = Arc::clone(&ready);
            std::thread::spawn(move || {
                ready.wait();
                pool.wait_for_target_or_halt(pid_a, Duration::from_secs(5))
            })
        };
        let t_b = {
            let pool = Arc::clone(&pool);
            let ready = Arc::clone(&ready);
            std::thread::spawn(move || {
                ready.wait();
                pool.wait_for_target_or_halt(pid_b, Duration::MAX)
            })
        };

        ready.wait();
        // Let both threads enter `wait_for_target_or_halt`, then finish `pid_a` before `pid_b`.
        std::thread::sleep(Duration::from_millis(10));
        assert!(pool.dir.send_signal(
            pid_a,
            SignalEnvelope::Message {
                from: RawWord::NIL,
                payload: DetachedTerm::immediate(RawWord::small(1)),
            },
        ));
        assert!(t_a.join().unwrap(), "waiter A must wake when pid_a exits");
        let rec_a = pool.take_completed_record(pid_a).expect("pid_a record");
        assert!(matches!(
            rec_a.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::small(11)
        ));

        assert!(pool.dir.send_signal(
            pid_b,
            SignalEnvelope::Message {
                from: RawWord::NIL,
                payload: DetachedTerm::immediate(RawWord::small(2)),
            },
        ));
        assert!(
            t_b.join().unwrap(),
            "waiter B must wake promptly without clobbering or Duration::MAX panic"
        );
        let rec_b = pool.take_completed_record(pid_b).expect("pid_b record");
        assert!(matches!(
            rec_b.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::small(22)
        ));
    }

    /// Watched completion records and waiter wakeups must only become observable
    /// after directory liveness ends and port/table/owner-resource teardown finishes.
    #[test]
    fn terminate_actor_and_undef_spawn_complete_teardown_before_waking_waiter() {
        struct ExitOrderHooks {
            target: AtomicU64,
            ports_closed: AtomicBool,
            tables_released: AtomicBool,
            resources_released: AtomicBool,
        }

        impl CoreSubsystemHooks for ExitOrderHooks {
            fn on_exit_close_ports(
                &self,
                dead_pid: RawWord,
                _reason: &DetachedTerm,
            ) -> Vec<PortNotice> {
                if dead_pid.0 == self.target.load(Ordering::Acquire) {
                    std::thread::yield_now();
                    self.ports_closed.store(true, Ordering::Release);
                }
                Vec::new()
            }

            fn on_exit_release_tables(&self, dead_pid: RawWord) {
                if dead_pid.0 == self.target.load(Ordering::Acquire) {
                    std::thread::yield_now();
                    self.tables_released.store(true, Ordering::Release);
                }
            }

            fn on_exit_owner_resources(&self, dead_pid: RawWord, _reason: &DetachedTerm) {
                if dead_pid.0 == self.target.load(Ordering::Acquire) {
                    std::thread::yield_now();
                    self.resources_released.store(true, Ordering::Release);
                }
            }
        }

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let pool =
            MultiSchedulerPool::new(1, Arc::new(CodeServer::new()), Arc::clone(&atoms), 4000);
        let hooks = Arc::new(ExitOrderHooks {
            target: AtomicU64::new(0),
            ports_closed: AtomicBool::new(false),
            tables_released: AtomicBool::new(false),
            resources_released: AtomicBool::new(false),
        });
        pool.dir
            .set_subsystems(Some(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>));

        // Spawn a waiting actor so we can record its exact pid into `hooks.target` before exit.
        let pid = pool.spawn_rust_async(Box::new(WaitMsgBody { ret: 99 }));
        hooks.target.store(pid.0, Ordering::Release);
        assert!(pool.dir.send_signal(
            pid,
            SignalEnvelope::Message {
                from: RawWord::NIL,
                payload: DetachedTerm::immediate(RawWord::small(0)),
            },
        ));

        assert!(pool.wait_for_target_or_halt(pid, Duration::from_secs(5)));
        assert!(
            !pool.dir.is_alive(pid),
            "process must not still appear alive once wait_for_target_or_halt returns"
        );
        assert!(hooks.ports_closed.load(Ordering::Acquire));
        assert!(hooks.tables_released.load(Ordering::Acquire));
        assert!(hooks.resources_released.load(Ordering::Acquire));

        // Early spawn-failure (`undef`) path must also end directory liveness before publication.
        let undef_pid = pool.spawn_beam_mfa("nonexistent_mod_xyz", "missing_fun", &[]);
        assert!(pool.wait_for_target_or_halt(undef_pid, Duration::from_secs(5)));
        assert!(
            !pool.dir.is_alive(undef_pid),
            "failed undef spawn must not appear alive once wait_for_target_or_halt returns"
        );

        // Quick ready actor smoke check.
        let quick = pool.spawn_rust_async(Box::new(ReadyBody { ret: 7 }));
        assert!(pool.wait_for_target_or_halt(quick, Duration::from_secs(5)));
        assert!(!pool.dir.is_alive(quick));
    }

    /// `wait_for_target_or_halt` must not return before `on_actor_exit` finishes (neither via
    /// Condvar wakeup nor via the 20 ms timeout poll), while `on_actor_exit` itself still
    /// observes `has_completed_record(pid) == true`.
    #[test]
    fn wait_for_target_or_halt_blocks_until_on_actor_exit_finishes_while_hook_sees_record() {
        struct SlowExitHook {
            pool: std::sync::OnceLock<Arc<MultiSchedulerPool>>,
            target: AtomicU64,
            saw_record: AtomicBool,
            hook_finished: AtomicBool,
        }

        impl CoreSubsystemHooks for SlowExitHook {
            fn on_actor_exit(
                &self,
                dead_pid: RawWord,
                _reason_atom: u32,
                _reason: &DetachedTerm,
                _seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
            ) {
                if dead_pid.0 == self.target.load(Ordering::Acquire) {
                    if let Some(pool) = self.pool.get() {
                        self.saw_record
                            .store(pool.has_completed_record(dead_pid), Ordering::Release);
                    }
                    // Exceed the 20ms `wait_timeout` poll interval so both the Condvar
                    // wake path and the periodic poll path are exercised.
                    std::thread::sleep(Duration::from_millis(60));
                    self.hook_finished.store(true, Ordering::Release);
                }
            }
        }

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let pool = Arc::new(MultiSchedulerPool::new(
            1,
            Arc::new(CodeServer::new()),
            Arc::clone(&atoms),
            4000,
        ));
        let hooks = Arc::new(SlowExitHook {
            pool: std::sync::OnceLock::new(),
            target: AtomicU64::new(0),
            saw_record: AtomicBool::new(false),
            hook_finished: AtomicBool::new(false),
        });
        let _ = hooks.pool.set(Arc::clone(&pool));
        pool.dir
            .set_subsystems(Some(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>));

        let pid = pool.spawn_rust_async(Box::new(WaitMsgBody { ret: 123 }));
        hooks.target.store(pid.0, Ordering::Release);
        assert!(pool.dir.send_signal(
            pid,
            SignalEnvelope::Message {
                from: RawWord::NIL,
                payload: DetachedTerm::immediate(RawWord::small(1)),
            },
        ));

        assert!(pool.wait_for_target_or_halt(pid, Duration::from_secs(5)));
        assert!(
            hooks.hook_finished.load(Ordering::Acquire),
            "wait_for_target_or_halt returned before on_actor_exit finished"
        );
        assert!(
            hooks.saw_record.load(Ordering::Acquire),
            "on_actor_exit must still observe has_completed_record(pid) == true"
        );
        pool.dir.set_subsystems(None);
    }

    /// `wait_until_idle` waits for the exit hooks, for the host-visible record,
    /// and for a process an exit hook starts, after a normal exit and after a
    /// spawn that could not start its process.
    #[test]
    fn wait_until_idle_covers_exit_hooks_and_what_they_spawn() {
        struct SpawningExitHook {
            pool: std::sync::OnceLock<std::sync::Weak<MultiSchedulerPool>>,
            successor: Mutex<Option<RawWord>>,
            exits: AtomicUsize,
        }

        impl CoreSubsystemHooks for SpawningExitHook {
            fn on_actor_exit(
                &self,
                _dead_pid: RawWord,
                _reason_atom: u32,
                _reason: &DetachedTerm,
                _seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
            ) {
                std::thread::sleep(Duration::from_millis(30));
                let pool = self.pool.get().and_then(std::sync::Weak::upgrade);
                if self.exits.fetch_add(1, Ordering::AcqRel).is_multiple_of(2)
                    && let Some(pool) = pool
                {
                    let successor = pool.spawn_rust_async(Box::new(ReadyBody { ret: 5 }));
                    *self.successor.lock().unwrap() = Some(successor);
                }
            }
        }

        let pool = Arc::new(MultiSchedulerPool::new(
            2,
            Arc::new(CodeServer::new()),
            Arc::new(AtomTable::with_bootstrap()),
            4000,
        ));
        let hooks = Arc::new(SpawningExitHook {
            pool: std::sync::OnceLock::new(),
            successor: Mutex::new(None),
            exits: AtomicUsize::new(0),
        });
        let _ = hooks.pool.set(Arc::downgrade(&pool));
        pool.dir
            .set_subsystems(Some(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>));

        // `spawn/1` of a term that is no fun cannot start its process.
        let spawn_no_fun = || {
            let (sched_id, pid, slot_idx) = pool.dir.reserve_pid_on(0);
            pool.results.lock().unwrap().watch(pid);
            pool.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
                pid,
                slot_idx,
                target: SpawnTarget::BeamClosure {
                    fun: DetachedTerm::immediate(RawWord::small(1)),
                },
                initial_link: None,
                initial_remote_link: None,
                initial_monitor: None,
                young_cap: 64,
                old_cap: 0,
                mem_opts: SpawnMemOpts::default(),
                group_leader: None,
                dictionary: Vec::new(),
                trace: Vec::new(),
                seq_token: None,
                spawn_reply: None,
            });
            pid
        };
        let starts: [&dyn Fn() -> RawWord; 2] = [
            &|| pool.spawn_rust_async(Box::new(ReadyBody { ret: 1 })),
            &spawn_no_fun,
        ];
        for (round, start) in starts.into_iter().enumerate() {
            let first = start();
            assert!(pool.wait_until_idle(Duration::from_secs(5)));
            assert_eq!(hooks.exits.load(Ordering::Acquire), 2 * (round + 1));
            let successor = hooks.successor.lock().unwrap().take().unwrap();
            for pid in [first, successor] {
                assert!(
                    pool.results.lock().unwrap().is_waiter_ready(pid),
                    "round {round}: idle before the record was published"
                );
            }
        }
        pool.dir.set_subsystems(None);
    }

    /// Only the timer a process waits on ends its wait.
    #[test]
    fn a_stale_timer_leaves_a_waiting_process_parked() {
        let mut sim = SimCluster::new(1, 0);
        let pid = sim.spawn_async_future(|handle| async move {
            handle.recv().await;
            RawWord::atom(ATOM_OK)
        });
        sim.run_until_quiescent(64, 100);
        let (_, _, slot) = pid.as_pid().unwrap();
        let shard = &mut sim.shards[0];
        let awaited = shard.timer_wheel.schedule(100, pid.0);
        let actor = shard.slots[slot as usize].as_mut().unwrap();
        actor.hot.status = ActorStatus::WaitingTimer;
        actor.hot.active_timer = awaited;
        shard.timer_wheel.schedule(5, pid.0);

        shard.advance_timers_to(10);
        let status =
            |shard: &SchedulerShard| shard.slots[slot as usize].as_ref().unwrap().hot.status;
        assert_eq!(status(shard), ActorStatus::WaitingTimer);
        assert!(shard.run_queue.is_empty());
        shard.advance_timers_to(100);
        assert_eq!(status(shard), ActorStatus::Runnable);
        assert_eq!(shard.run_queue.len(), 1);
    }

    /// A message wakes a waiting process and a suspend signal behind it in the same
    /// drain suspends it again: nothing queues the now-suspended process, and the
    /// resume that ends the suspension queues it once.
    #[test]
    fn a_suspend_behind_a_waking_message_defers_the_wake_to_the_resume() {
        let mut sim = SimCluster::new(1, 0);
        let pid = sim.spawn_async_future(|handle| async move {
            handle.recv().await;
            RawWord::atom(ATOM_OK)
        });
        let suspender = sim.spawn_async_future(|handle| async move {
            handle.recv().await;
            RawWord::atom(ATOM_OK)
        });
        sim.run_until_quiescent(64, 100);
        let (_, _, slot) = pid.as_pid().unwrap();
        let dir = Arc::clone(&sim.dir);
        let shard = &mut sim.shards[0];
        let status =
            |shard: &SchedulerShard| shard.slots[slot as usize].as_ref().unwrap().hot.status;
        assert_eq!(status(shard), ActorStatus::WaitingRecv);
        assert!(shard.run_queue.is_empty());

        assert!(dir.send_signal(
            pid,
            SignalEnvelope::Message {
                from: suspender,
                payload: DetachedTerm::immediate(RawWord::small(1)),
            },
        ));
        assert!(dir.send_signal(
            pid,
            SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }),
        ));
        shard.drain_signals_for_slot(slot);
        assert_eq!(status(shard), ActorStatus::Suspended);
        assert!(
            shard.run_queue.is_empty(),
            "a suspended process must not be queued by the wake"
        );

        assert!(dir.send_signal(
            pid,
            SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender }),
        ));
        shard.drain_signals_for_slot(slot);
        assert_eq!(status(shard), ActorStatus::Runnable);
        assert_eq!(shard.run_queue.len(), 1, "the resume queues it once");

        // Suspending and resuming an already-queued runnable process in one
        // drain must keep its single run-queue entry instead of duplicating it.
        assert!(dir.send_signal(
            pid,
            SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }),
        ));
        assert!(dir.send_signal(
            pid,
            SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender }),
        ));
        shard.drain_signals_for_slot(slot);
        assert_eq!(status(shard), ActorStatus::Runnable);
        assert_eq!(
            shard.run_queue.len(),
            1,
            "an already-queued process must not be queued twice on suspend+resume"
        );
    }

    #[test]
    fn watching_an_already_completed_pid_does_not_leak_a_watch() {
        let pid = RawWord::local_pid(0, 42, 0);
        let mut records = CompletedRecords::default();
        assert!(records.watch(pid));
        assert!(records.is_watched(pid));
        let leftover = records.record(
            pid,
            CompletedActorRecord {
                normal_return: Some(DetachedTerm::immediate(RawWord::atom(ATOM_OK))),
                uncaught_exception: None,
                exit_reason: DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
                total_reds: 1,
            },
            true,
        );
        assert!(leftover.is_none());
        assert!(!records.is_watched(pid));
        assert!(
            !records.watch(pid),
            "already-completed pid must not claim a new watch"
        );
        assert!(
            !records.is_watched(pid),
            "already-completed pid must not be reinserted into watched"
        );
        assert!(records.take(pid).is_some());
        assert!(!records.is_watched(pid));
    }

    /// `SimCluster::restore_snapshot_actors` rejects out-of-range `sched_id`,
    /// mismatched PID coordinates, and duplicate `(sched_id, slot_idx)` entries instead of
    /// silently wrapping shards or double-counting live slots.
    #[test]
    fn restore_snapshot_actors_rejects_out_of_range_scheduler_and_pid_mismatch() {
        let mut sim = SimCluster::new(1, 0);
        let module = Arc::new(CodeModule::new(1, &[], vec![], &[], 0));
        let make_actor = |sched_id: u16, slot_idx: u32, pid: RawWord| RestoredActorInput {
            sched_id,
            slot_idx,
            generation: 0,
            initial_call: None,
            pid,
            status: ActorStatus::WaitingRecv,
            trap_exit: false,
            gates: 0,
            pc: 0,
            reds: 4000,
            total_reds: 0,
            timer_remaining_ms: None,
            reply_alias_token: 0,
            msg_head: 0,
            save_cursor: 0,
            x: [RawWord::NIL; 6],
            y_top: 0,
            x_live: 0,
            x_ext: Vec::new(),
            old_space: dreamvm_core_heap::region::OldSpace::Owned(Vec::new_in(OriginAlloc::new())),
            bins: Vec::new(),
            cold_carriers: Vec::new(),
            group_leader: RawWord::NIL,
            process_dict: Vec::new(),
            mailbox_entries: Vec::new(),
            mailbox_markers: [dreamvm_core_actor::RecvMarkerSlot::default();
                dreamvm_core_actor::RECV_MARKER_SLOTS],
            mailbox_unread_count: 0,
            mailbox_prio_count: 0,
            monitors: Vec::new(),
            links: Vec::new(),
            module: Arc::clone(&module),
            active_mod_id: 0,
            call_frames: Vec::new(),
            catch_frames: Vec::new(),
            saved_words: Vec::new(),
            cold_meta: None,
        };

        // 1. Out-of-range scheduler ID (`sched_id == 2` on a 1-shard cluster).
        let bad_sched_pid = RawWord::local_pid(2, 0, 1);
        let err = sim
            .restore_snapshot_actors(vec![make_actor(2, 1, bad_sched_pid)], &[])
            .unwrap_err();
        assert_eq!(
            err,
            SnapshotRestoreError::SchedulerOutOfRange {
                pid: bad_sched_pid,
                sched_id: 2,
                num_schedulers: 1,
            }
        );
        assert_eq!(sim.dir.live_actors.load(Ordering::Acquire), 0);

        // 2. PID coordinate disagrees with `(sched_id, generation, slot_idx)`.
        let wrong_pid = RawWord::local_pid(0, 0, 99);
        let err = sim
            .restore_snapshot_actors(vec![make_actor(0, 1, wrong_pid)], &[])
            .unwrap_err();
        assert_eq!(
            err,
            SnapshotRestoreError::PidCoordinateMismatch {
                pid: wrong_pid,
                sched_id: 0,
                generation: 0,
                slot_idx: 1,
            }
        );
        assert_eq!(sim.dir.live_actors.load(Ordering::Acquire), 0);

        // 3. Duplicate `(sched_id, slot_idx)` with distinct generations must be rejected.
        let pid_gen0 = RawWord::local_pid(0, 0, 1);
        let pid_gen1 = RawWord::local_pid(0, 1, 1);
        let mut second = make_actor(0, 1, pid_gen1);
        second.generation = 1;
        let err = sim
            .restore_snapshot_actors(vec![make_actor(0, 1, pid_gen0), second], &[])
            .unwrap_err();
        assert_eq!(
            err,
            SnapshotRestoreError::DuplicateActorSlot {
                pid: pid_gen1,
                sched_id: 0,
                slot_idx: 1,
            }
        );
        assert_eq!(sim.dir.live_actors.load(Ordering::Acquire), 0);
    }

    /// `{abs, true}` BIF timers due at or before `now_ms` fire inline even
    /// when `clock_ms > 0`, and `process_info/2` validates items before cross-process routing.
    #[test]
    fn abs_bif_timer_inline_expiry_and_process_info_upfront_validation() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            2,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        dir.seed_virtual_clock_ms(500);
        let (_, self_pid, _) = dir.reserve_pid_local_or_round_robin(0);
        let (_, other_pid, _) = dir.reserve_pid_local_or_round_robin(1);

        let mut heap = RegionOwner::with_capacity(256, 0);
        let module = CodeModule::new(1, &[], vec![], &[], 0);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(500);
        let mut outbox = Vec::new();
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut active_mod_id = 0u32;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let mut gates = 0u32;
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());
        let mut events = Vec::new();

        let mut env = InterpTurnEnv {
            self_pid,
            raising_bif: None,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reductions,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut young_stack_watermark,
            ic_table: &mut ic_table,
        };
        let mut kctx = KernelTurnCtx {
            dir: &dir,
            events: &mut events,
            terminate_self: None,
            trap_exit: &mut trap_exit,
            links: &mut links,
            monitored_by: &[],
            gates: &mut gates,
            default_young_cap: 256,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };

        // Build `[{abs, true}]`.
        let abs_opt = alloc_tuple_gc(
            &mut env,
            &[RawWord::atom(atoms.intern("abs")), RawWord::atom(ATOM_TRUE)],
        );
        let opts_list = alloc_cons_gc(&mut env, abs_opt, RawWord::nil());
        let start_ms = dreamvm_core_heap::clock::MONOTONIC_START_NS / 1_000_000;

        // 1. Absolute deadline at `start_ms + 400` (`clock_ms = 400 <= now_ms = 500`):
        //    must fire inline immediately despite `clock_ms != 0`.
        env.regs[0] = RawWord::small(start_ms + 400);
        env.regs[1] = other_pid;
        env.regs[2] = RawWord::small(42);
        env.regs[3] = opts_list;
        let _tref_due = eval_start_or_send_timer_bif(&mut env, &mut kctx, 0, 4000, false, 4)
            .expect("due abs timer must succeed");
        let other_slot = dir.slot_for_pid(other_pid).expect("other slot");
        let mut drained = Vec::new_in(OriginAlloc::new());
        other_slot.drain_into(&mut drained);
        assert_eq!(
            drained.len(),
            1,
            "already-due positive {{abs, true}} timer must expire inline"
        );

        // 2. Future absolute deadline at `start_ms + 600` (`clock_ms = 600 > now_ms = 500`):
        //    must NOT expire inline.
        env.regs[0] = RawWord::small(start_ms + 600);
        env.regs[1] = other_pid;
        env.regs[2] = RawWord::small(43);
        env.regs[3] = opts_list;
        let _tref_future = eval_start_or_send_timer_bif(&mut env, &mut kctx, 0, 4000, false, 4)
            .expect("future abs timer must succeed");
        drained.clear();
        other_slot.drain_into(&mut drained);
        assert!(
            drained.is_empty(),
            "future {{abs, true}} timer must not expire inline"
        );

        // 3. `process_info/2` targeting live `other_pid` with an unknown item atom must
        //    raise `badarg` immediately without parking or routing a signal to `other_pid`.
        env.regs[0] = other_pid;
        env.regs[1] = RawWord::atom(atoms.intern("definitely_not_a_process_info_item"));
        let mut r = 4000u32;
        let pi_res = eval_process_info(&mut env, &mut kctx, 0, &mut r, 2);
        assert!(
            matches!(pi_res, Err(Err(out)) if out.kind == TurnKind::Fault),
            "invalid process_info/2 item on live target must raise badarg upfront, got {pi_res:?}"
        );
        assert!(
            kctx.events.is_empty(),
            "invalid process_info/2 must not enqueue a cross-process request signal"
        );

        // 4. An improper item list is `badarg` upfront too, whatever its leading item.
        let improper = alloc_cons_gc(
            &mut env,
            RawWord::atom(atoms.intern("registered_name")),
            RawWord::atom(atoms.intern("not_a_list")),
        );
        env.regs[0] = other_pid;
        env.regs[1] = improper;
        let mut r = 4000u32;
        let pi_res = eval_process_info(&mut env, &mut kctx, 0, &mut r, 2);
        assert!(
            matches!(pi_res, Err(Err(out)) if out.kind == TurnKind::Fault),
            "an improper process_info/2 item list must raise badarg upfront, got {pi_res:?}"
        );
        assert!(
            kctx.events.is_empty(),
            "an improper item list must not enqueue a cross-process request signal"
        );
    }

    /// `notify_literal_area_collector` retains undelivered notice debt when
    /// `route_signal` refuses delivery and delivers the owed `copy_literals` notice later.
    #[test]
    fn notify_literal_area_collector_retains_debt_when_routing_fails() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, from_pid, _) = dir.reserve_pid_local_or_round_robin(0);

        // Load a real `.beam` module twice and purge the old version so `literal_pool`
        // retires its literal area and owes a `copy_literals` notification.
        let m1 =
            dreamvm_core_code::beam_loader::load_beam_module(crate::DREAMVM_USER_IO_BEAM, &atoms)
                .expect("load user_io v1");
        let mod_atom = m1.name_atom;
        let _ = cs.register_module(m1);
        let m2 =
            dreamvm_core_code::beam_loader::load_beam_module(crate::DREAMVM_USER_IO_BEAM, &atoms)
                .expect("load user_io v2");
        let _ = cs.register_module(m2);
        let _ = cs.purge(mod_atom, |_| 0);

        // Point `literal_area_collector` at an unallocated/dead pid so `route_signal` returns false.
        let dead_collector = RawWord::local_pid(0, 77, 999);
        let _ = cs.literal_area_collector.set(dead_collector);
        let mut shard = SchedulerShard::new(
            0,
            0,
            Arc::clone(&dir),
            Arc::new(cs),
            Arc::clone(&atoms),
            None,
        );
        shard.notify_literal_area_collector(from_pid);
        assert_eq!(
            dir.pending_literal_collector_notices(),
            1,
            "refused collector notice must be retained on PidSlotDirectory"
        );

        // Now point a fresh shard sharing `dir` at a live collector pid and retry.
        let (_, live_collector, _) = dir.reserve_pid_local_or_round_robin(0);
        let cs_live = CodeServer::new();
        let _ = cs_live.literal_area_collector.set(live_collector);
        let mut shard_live = SchedulerShard::new(
            0,
            0,
            Arc::clone(&dir),
            Arc::new(cs_live),
            Arc::clone(&atoms),
            None,
        );
        shard_live.notify_literal_area_collector(from_pid);
        assert_eq!(
            dir.pending_literal_collector_notices(),
            0,
            "retained notice debt must clear once delivered"
        );
        let slot = dir.slot_for_pid(live_collector).expect("collector slot");
        let mut inbox = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut inbox);
        assert_eq!(inbox.len(), 1);
        let expected_atom = RawWord::atom(atoms.intern("copy_literals"));
        assert!(matches!(
            &inbox[0],
            SignalEnvelope::Message {
                payload: DetachedTerm::Immediate(w),
                ..
            } if *w == expected_atom
        ));
    }

    /// Tail BIF returns restoring a cross-module caller must select the CoW
    /// debug-instrumented caller module when `DEBUG_BREAK` is active.
    #[test]
    fn tail_bif_return_restores_cow_debug_caller_image_when_debug_break_is_active() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        let caller_loaded =
            dreamvm_core_code::beam_loader::load_beam_module(crate::DREAMVM_USER_IO_BEAM, &atoms)
                .expect("load user_io fixture");
        let caller_mod_atom = caller_loaded.name_atom;
        let first_line = *caller_loaded
            .executable_lines()
            .first()
            .expect("fixture has line table");
        let _ = cs.register_module(caller_loaded);
        let caller_mod_id = cs.active_id_of(caller_mod_atom).expect("caller mod id");
        cs.set_cow_line_breakpoint(caller_mod_atom, first_line, true)
            .expect("arm CoW line breakpoint");

        let callee_atom = atoms.intern("tail_callee");
        let callee_mod = CodeModule::new(callee_atom, &[], vec![], &[], 0);
        let _ = cs.register_module(callee_mod);
        let callee_mod_id = cs.active_id_of(callee_atom).expect("callee mod id");
        let plain_caller_ptr = cs.get_by_id(caller_mod_id).unwrap() as *const CodeModule;
        let inst_caller_ptr =
            cs.instrumented_ref_for_mod_id(caller_mod_id)
                .expect("CoW instrumented caller image") as *const CodeModule;
        assert_ne!(plain_caller_ptr, inst_caller_ptr);

        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let mut heap = RegionOwner::with_capacity(64, 0);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        call_frames.push(CallFrame {
            ret_pc: 0,
            caller_mod_id,
            ret_dst: dreamvm_core_code::CALL_FRAME_BEAM_MARKER,
            saved_base: 0,
            saved_count: 0,
        });
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut active_mod_id = callee_mod_id;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let mut gates = gate_bits::DEBUG_BREAK;
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());
        let mut events = Vec::new();

        let mut env = InterpTurnEnv {
            self_pid: RawWord::local_pid(0, 0, 1),
            raising_bif: None,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reductions,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: cs.get_by_id(callee_mod_id).unwrap(),
            active_mod_id: &mut active_mod_id,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut young_stack_watermark,
            ic_table: &mut ic_table,
        };
        let mut kctx = KernelTurnCtx {
            dir: &dir,
            events: &mut events,
            terminate_self: None,
            trap_exit: &mut trap_exit,
            links: &mut links,
            monitored_by: &[],
            gates: &mut gates,
            default_young_cap: 64,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };
        let mut r = 4000u32;
        let next_pc = crate::beam_ops::finish_bif_call_return(
            &mut env,
            0,
            &mut r,
            RawWord::atom(ATOM_OK),
            true,
            Some(&mut kctx),
        )
        .expect("tail BIF return should jump to caller ret_pc");
        assert_eq!(next_pc, Some(0));
        assert_eq!(*env.active_mod_id, caller_mod_id);
        assert_eq!(
            env.module as *const CodeModule, inst_caller_ptr,
            "tail BIF return with DEBUG_BREAK must restore the CoW debug caller image"
        );
    }

    #[test]
    fn update_jit_exclude_gate_preserves_interp_required_bits_when_save_calls_clears() {
        let mut cold = dreamvm_core_actor::ColdSuspendedState::new_empty();
        cold.save_calls = 4;
        let mut gates = gate_bits::TRACE_CALLS | gate_bits::JIT_EXCLUDE;
        update_jit_exclude_gate(&mut gates, Some(&cold));
        assert_ne!(gates & gate_bits::JIT_EXCLUDE, 0);

        // Clearing `save_calls` to 0 must keep `JIT_EXCLUDE` set while `TRACE_CALLS` is active.
        cold.save_calls = 0;
        update_jit_exclude_gate(&mut gates, Some(&cold));
        assert_ne!(
            gates & gate_bits::JIT_EXCLUDE,
            0,
            "JIT_EXCLUDE must stay set while TRACE_CALLS (INTERP_REQUIRED_MASK) is active"
        );

        // Once all INTERP_REQUIRED_MASK bits are cleared and save_calls == 0, JIT_EXCLUDE clears.
        gates &= !gate_bits::TRACE_CALLS;
        update_jit_exclude_gate(&mut gates, Some(&cold));
        assert_eq!(gates & gate_bits::JIT_EXCLUDE, 0);

        // Also test via real `process_flag(save_calls, 0)` on a call-traced actor with active tracing.
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = Arc::new(PidSlotDirectory::new(1, 1, 2, 3));
        let (_, self_pid, _) = dir.reserve_pid_on(0);
        let (_, tracer_pid, _) = dir.reserve_pid_on(0);
        let cs = CodeServer::new();
        let module = CodeModule::new(atoms.intern("jit_gate_probe"), &[], [], &[], 0);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut heap = RegionOwner::with_capacity(64, 0);
        let mut gc_reds = 0u32;
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut active_mod_id = 0u32;
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_box = Some(dreamvm_core_actor::ColdSuspendedState::new_empty());
        let mut gates = 0u32;
        dreamvm_core_actor::apply_trace_flags(
            &mut gates,
            cold_box.as_deref_mut().unwrap(),
            None,
            true,
            dreamvm_core_actor::actor_trace_flags::TF_CALL,
            Some(tracer_pid),
            tracer_pid,
        );
        assert_ne!(gates & gate_bits::TRACE_CALLS, 0);
        assert_ne!(gates & gate_bits::JIT_EXCLUDE, 0);

        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut y_mark = 0usize;
        let mut ic_table = [];
        let mut events = Vec::new();
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());

        let save_calls_a = RawWord::atom(atoms.intern("save_calls"));
        for &(depth, expect_prev) in &[(8i64, 0i64), (0i64, 8i64)] {
            xregs.regs()[0] = save_calls_a;
            xregs.regs()[1] = RawWord::small(depth);
            let mut env = InterpTurnEnv {
                raising_bif: None,
                self_pid,
                regs: xregs.regs(),
                x_window: 16,
                fregs: &mut fregs,
                heap: &mut heap,
                gc_reductions: &mut gc_reds,
                mailbox: &mut mailbox,
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                module: &module,
                active_mod_id: &mut active_mod_id,
                code_server: Some(&cs),
                atoms: Some(&atoms),
                call_frames: &mut call_frames,
                catch_frames: &mut catch_frames,
                saved_words: &mut saved_words,
                cold_suspended: &mut cold_box,
                pc: &mut pc,
                reductions_left: &mut reds,
                msg_head: &mut msg_head,
                save_cursor: &mut save_cursor,
                young_stack_watermark: &mut y_mark,
                ic_table: &mut ic_table,
            };
            let mut kctx = KernelTurnCtx {
                dir: &dir,
                events: &mut events,
                terminate_self: None,
                trap_exit: &mut trap_exit,
                links: &mut links,
                monitored_by: &[],
                gates: &mut gates,
                default_young_cap: 64,
                default_old_cap: 0,
                total_reds_base: 0,
                turn_budget: 4000,
                answering_for_rust_home: false,
            };
            let prev = eval_process_flag(&mut env, &mut kctx, 0, 4000)
                .expect("process_flag(save_calls, N)");
            assert_eq!(prev, RawWord::small(expect_prev));
            assert_ne!(
                gates & gate_bits::JIT_EXCLUDE,
                0,
                "JIT_EXCLUDE must stay armed after process_flag(save_calls, {depth})"
            );
            assert_ne!(
                gates & gate_bits::TRACE_CALLS,
                0,
                "TRACE_CALLS must remain armed"
            );
        }
    }

    #[test]
    fn scheduler_shard_local_index_verifies_resident_slot_occupancy() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let sim = SimCluster::with_code_and_atoms(2, 0x10CA1, Arc::new(CodeServer::new()), atoms);

        // 1. A PID reserved on shard 0 whose actor slot has not been populated yet must return None.
        let (_, unpop_pid, _) = sim.dir.reserve_pid_on(0);
        assert_eq!(
            sim.shards[0].local_index(unpop_pid),
            None,
            "unpopulated local slot must not report a resident index"
        );

        // 2. A PID reserved on shard 1 whose directory route points to shard 0 (mid-flight migration)
        //    must return None while shard 0's slot is empty or occupied by a different actor.
        let (_, migrated_pid, _) = sim.dir.reserve_pid_on(1);
        let slot_arc = sim.dir.slot_for_pid(migrated_pid).expect("migrated slot");
        slot_arc.set_route(0, 0);
        assert_eq!(
            sim.shards[0].local_index(migrated_pid),
            None,
            "mid-flight migrated PID with empty destination slot must return None"
        );

        // Populate shard 0 slot 0 with a different actor -> still None for migrated_pid, Some(0) for occupant.
        let mut sim = sim;
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let (_, occupant_pid, _) = sim.dir.reserve_pid_on(0);
        sim.shards[0].ensure_slot_len(0);
        sim.shards[0].slots[0] = Some(Actor::new_beam(occupant_pid, Arc::clone(&code), 16, 0));
        assert_eq!(
            sim.shards[0].local_index(migrated_pid),
            None,
            "destination slot occupied by another PID must return None"
        );

        // Once the migrated actor actually resides in shard 0 slot 0, local_index returns Some(0).
        sim.shards[0].slots[0] = Some(Actor::new_beam(migrated_pid, code, 16, 0));
        assert_eq!(sim.shards[0].local_index(migrated_pid), Some(0));
    }

    #[test]
    fn scheduler_wall_time_releases_when_enabling_actor_exits() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut sim =
            SimCluster::with_code_and_atoms(1, 0x57A11, Arc::new(CodeServer::new()), atoms);
        let dir1 = Arc::clone(&sim.dir);
        let dir2 = Arc::clone(&sim.dir);
        let p1 = sim.spawn_async_future(move |handle| async move {
            let pid = handle.pid();
            assert!(!dir1.set_scheduler_wall_time(pid, true));
            handle.sleep_ms(10).await;
            assert!(dir1.set_scheduler_wall_time(pid, false));
            RawWord::atom(ATOM_OK)
        });
        let p2 = sim.spawn_async_future(move |handle| async move {
            let pid = handle.pid();
            handle.sleep_ms(5).await;
            assert!(dir2.set_scheduler_wall_time(pid, true));
            // Exit without calling false: terminate_actor must release p2's hold.
            handle.sleep_ms(20).await;
            RawWord::atom(ATOM_OK)
        });
        sim.run_until_quiescent(64, 5_000);
        assert!(sim.has_completed_record(p1));
        assert!(sim.has_completed_record(p2));
        assert!(
            !sim.dir.statistics.scheduler_wall_time_enabled(),
            "wall-time sampling must disable automatically once the last holder exits"
        );
    }

    #[test]
    fn handle_own_signals_for_info_checks_alias_generation_and_causal_self_events() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid_gen1, _) = dir.reserve_pid_on(0);
        let stale_alias = dreamvm_core_actor::pack_alias_ref_id_for_pid(pid_gen1, false, false);
        dir.release_pid(pid_gen1);
        let (_, self_pid, _) = dir.reserve_pid_on(0);
        assert_ne!(self_pid, pid_gen1);

        let own_alias = dreamvm_core_actor::pack_alias_ref_id_for_pid(self_pid, false, false);
        let module = CodeModule::new(1, &[], [], &[], 0);
        let cs = CodeServer::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut heap = RegionOwner::with_capacity(64, 0);
        let mut gc_reds = 0u32;
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut active_mod_id = 0u32;
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_box = Some(dreamvm_core_actor::ColdSuspendedState::new_empty());
        cold_box
            .as_mut()
            .expect("cold state")
            .active_aliases
            .push(own_alias);
        let mut gates = 0u32;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut y_mark = 0usize;
        let mut ic_table = [];
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());

        let causal_token = || {
            Box::new(dreamvm_core_actor::CausalToken {
                context_id: 1,
                serial: 1,
                ingress_tag: 0,
                flags: 0,
                origin_ts_ns: 0,
                origin_pid: self_pid,
                parent_pid: self_pid,
            })
        };

        // 1. Stale-generation alias events on the same `(sched, slot)` must be ignored (`0` reds).
        let mut events = vec![
            KernelTurnEvent::AliasSend {
                alias_ref: stale_alias,
                payload: DetachedTerm::immediate(RawWord::small(7)),
                priority: false,
            },
            KernelTurnEvent::AliasExit {
                alias_ref: stale_alias,
                reason: DetachedTerm::immediate(RawWord::atom(ATOM_OK)),
                priority: false,
            },
        ];
        {
            let mut env = InterpTurnEnv {
                raising_bif: None,
                self_pid,
                regs: xregs.regs(),
                x_window: 16,
                fregs: &mut fregs,
                heap: &mut heap,
                gc_reductions: &mut gc_reds,
                mailbox: &mut mailbox,
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                module: &module,
                active_mod_id: &mut active_mod_id,
                code_server: Some(&cs),
                atoms: Some(&atoms),
                call_frames: &mut call_frames,
                catch_frames: &mut catch_frames,
                saved_words: &mut saved_words,
                cold_suspended: &mut cold_box,
                pc: &mut pc,
                reductions_left: &mut reds,
                msg_head: &mut msg_head,
                save_cursor: &mut save_cursor,
                young_stack_watermark: &mut y_mark,
                ic_table: &mut ic_table,
            };
            let mut kctx = KernelTurnCtx {
                dir: &dir,
                events: &mut events,
                terminate_self: None,
                trap_exit: &mut trap_exit,
                links: &mut links,
                monitored_by: &[],
                gates: &mut gates,
                default_young_cap: 64,
                default_old_cap: 0,
                total_reds_base: 0,
                turn_budget: 4000,
                answering_for_rust_home: false,
            };
            assert_eq!(handle_own_signals_for_info(&mut env, &mut kctx), 0);
        }
        assert_eq!(events.len(), 2);
        assert_eq!(mailbox.unread_len(0), 0);

        // 2. Self-targeted `CausalSend` and `CausalAliasSend` trigger flush and enqueue cleanly.
        events.clear();
        events.push(KernelTurnEvent::CausalSend {
            target: self_pid,
            payload: DetachedTerm::immediate(RawWord::small(11)),
            seq_token: None,
            causal_token: causal_token(),
        });
        events.push(KernelTurnEvent::CausalAliasSend {
            alias_ref: own_alias,
            payload: DetachedTerm::immediate(RawWord::small(22)),
            priority: false,
            seq_token: None,
            causal_token: causal_token(),
        });
        {
            let mut env = InterpTurnEnv {
                raising_bif: None,
                self_pid,
                regs: xregs.regs(),
                x_window: 16,
                fregs: &mut fregs,
                heap: &mut heap,
                gc_reductions: &mut gc_reds,
                mailbox: &mut mailbox,
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                module: &module,
                active_mod_id: &mut active_mod_id,
                code_server: Some(&cs),
                atoms: Some(&atoms),
                call_frames: &mut call_frames,
                catch_frames: &mut catch_frames,
                saved_words: &mut saved_words,
                cold_suspended: &mut cold_box,
                pc: &mut pc,
                reductions_left: &mut reds,
                msg_head: &mut msg_head,
                save_cursor: &mut save_cursor,
                young_stack_watermark: &mut y_mark,
                ic_table: &mut ic_table,
            };
            let mut kctx = KernelTurnCtx {
                dir: &dir,
                events: &mut events,
                terminate_self: None,
                trap_exit: &mut trap_exit,
                links: &mut links,
                monitored_by: &[],
                gates: &mut gates,
                default_young_cap: 64,
                default_old_cap: 0,
                total_reds_base: 0,
                turn_budget: 4000,
                answering_for_rust_home: false,
            };
            assert_eq!(handle_own_signals_for_info(&mut env, &mut kctx), 1);
        }
        assert!(events.is_empty());
        assert_eq!(mailbox.unread_len(0), 2);
    }
}

#[cfg(test)]
mod idle_literal_refresh_tests {
    use super::*;

    fn literal_module(
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        insns: &[dreamvm_core_code::Insn],
        tag_val: i64,
    ) -> CodeModule {
        let mod_atom = atoms.intern(mod_name);
        let fun_atom = atoms.intern(fun_name);
        let lits = [
            RawWord::nil(),
            RawWord::tuple_header(1),
            RawWord::small(tag_val),
        ];
        let roots = [RawWord::direct(
            TAG_TUPLE,
            dreamvm_core_word::SPACE_LITERAL,
            1,
        )];
        let mut m = CodeModule::new(mod_atom, insns, Arc::from(lits), &roots, 0);
        m.exports.insert((fun_atom, 0), 0);
        let mut funcs = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        funcs.push(dreamvm_core_code::FunctionDesc {
            fun_atom,
            arity: 0,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        });
        m.functions = funcs.into_boxed_slice();
        m
    }

    #[test]
    fn idle_waiting_recv_process_releases_superseded_literal_snapshots() {
        use dreamvm_core_code::{Insn, Opcode};

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        cs.register_module(literal_module(
            &atoms,
            "idle_waiter_mod",
            "wait",
            &[
                Insn::load_literal(0, 0),
                Insn::pack_ri32(Opcode::BWait, 0, 0, 1),
            ],
            100,
        ));
        let mut sim =
            SimCluster::with_code_and_atoms(2, 0x1d1e_2026, Arc::new(cs), Arc::clone(&atoms));

        let waiter_pid = sim.spawn_beam_mfa("idle_waiter_mod", "wait", &[]);
        let _ = sim.run_until_quiescent(64, 64);

        let (waiter_sched, waiter_slot) = sim
            .dir
            .slot_for_pid(waiter_pid)
            .expect("waiter slot")
            .route();
        assert_eq!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .expect("waiter actor")
                .hot
                .status,
            ActorStatus::WaitingRecv
        );

        let snap_v1 = sim.code_server.global_literals();
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&snap_v1)
        );

        let mut superseded = vec![snap_v1];
        for step in 1..=3 {
            let mod_name = format!("lazy_loaded_mod_{step}");
            let m = literal_module(
                &atoms,
                &mod_name,
                "run",
                &[Insn::load_literal(0, 0), Insn::ret(0)],
                100 + step,
            );
            sim.mutate_code_server(|cs| {
                cs.register_module(m);
            });
            let worker = sim.spawn_beam_mfa(&mod_name, "run", &[]);
            let _ = sim.run_until_quiescent(64, 64);
            assert!(sim.completed_record(worker).is_some());
            superseded.push(sim.code_server.global_literals());
        }

        let latest = superseded.pop().expect("latest snapshot");
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&latest),
            "parked WaitingRecv actor must adopt the latest literal snapshot during maintenance"
        );
        for (idx, old_snap) in superseded.iter().enumerate() {
            assert_eq!(
                old_snap.strong_count(),
                1,
                "superseded snapshot #{idx} must have no remaining VM or actor references"
            );
        }

        // While a retired literal area is actively being released (`needs_release_check()`),
        // maintenance must NOT bypass `CopyLiterals` by swapping `heap.lit` prematurely.
        sim.mutate_code_server(|cs| {
            let m = literal_module(
                &atoms,
                "retire_target_mod",
                "noop",
                &[Insn::load_literal(0, 0), Insn::ret(0)],
                999,
            );
            cs.register_module(m);
            let _ = cs.global_literals();
        });
        for shard in &mut sim.shards {
            shard.drain_spawns_and_signals();
        }
        let pre_active = sim.code_server.global_literals();
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&pre_active)
        );
        sim.delete_module("retire_target_mod").unwrap();
        assert!(sim.soft_purge("retire_target_mod"));
        assert!(sim.code_server.literal_pool().switch_area());
        assert!(pre_active.needs_release_check());
        for shard in &mut sim.shards {
            shard.drain_spawns_and_signals();
        }
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&pre_active),
            "idle sweep must leave heap.lit untouched while an active literal release hazard is pending"
        );

        // Once the active area is reclaimed (all copies complete), the hazard floor
        // advances past `pre_active` (`pre_active.needs_release_check()` stays true),
        // while the freshly published post-reclaim snapshot has no active release.
        // The idle sweep must advance the parked BEAM actor past `pre_active` and
        // continue advancing it on subsequent publications.
        assert!(!sim.code_server.literal_pool().switch_area());
        assert!(pre_active.needs_release_check());
        let post_reclaim = sim.code_server.global_literals();
        assert!(!post_reclaim.needs_release_check());
        for shard in &mut sim.shards {
            shard.drain_spawns_and_signals();
        }
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&post_reclaim),
            "idle sweep must advance parked BEAM actor after reclaim completes"
        );
        assert_eq!(
            pre_active.strong_count(),
            1,
            "pre-reclaim snapshot must not remain pinned by the parked BEAM actor"
        );

        sim.mutate_code_server(|cs| {
            let m = literal_module(
                &atoms,
                "post_reclaim_mod",
                "run",
                &[Insn::load_literal(0, 0), Insn::ret(0)],
                1001,
            );
            cs.register_module(m);
        });
        let worker = sim.spawn_beam_mfa("post_reclaim_mod", "run", &[]);
        let _ = sim.run_until_quiescent(64, 64);
        assert!(sim.completed_record(worker).is_some());
        let after_reclaim_load = sim.code_server.global_literals();
        assert!(
            sim.shards[waiter_sched as usize].slots[waiter_slot as usize]
                .as_ref()
                .unwrap()
                .exec
                .heap
                .lit
                .ptr_eq(&after_reclaim_load),
            "idle sweep must continue advancing parked BEAM actor on subsequent publications"
        );
        assert_eq!(
            post_reclaim.strong_count(),
            1,
            "post-reclaim snapshot must be released after subsequent publication"
        );
    }
}

/// Two schedulers of a worker pool, stepped by hand.
#[cfg(test)]
mod code_coordinator_tests {
    use super::*;
    use dreamvm_core_code::{CoverageMode, Insn, Opcode};

    struct HandPool {
        coord: Arc<CodeCoordinator>,
        shards: Vec<SchedulerShard>,
        module: u32,
    }

    impl HandPool {
        /// A process waits on the first scheduler in what is now the old code of `module`.
        fn with_old_code_in_use() -> (Self, RawWord) {
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let module = atoms.intern("held");
            let mut code = CodeServer::new();
            code.register_module(waiting_module(&atoms));
            let mut sim = SimCluster::with_code_and_atoms(2, 7, Arc::new(code), Arc::clone(&atoms));
            let on_first = SpawnMemOpts {
                bound_scheduler: 1,
                ..SpawnMemOpts::default()
            };
            let pid = sim.spawn_beam_mfa_with("held", "wait", &[], on_first);
            sim.run_until_quiescent(64, 64);
            sim.mutate_code_server(|code| code.load_together(vec![waiting_module(&atoms)]))
                .expect("second version");
            let done_pair = Arc::default();
            let halt_status = Arc::new(AtomicI64::new(NO_HALT_STATUS));
            let coord = Arc::new(CodeCoordinator::new(
                Arc::clone(&sim.code_cell),
                &sim.dir,
                &atoms,
                &sim.results,
                &done_pair,
                &halt_status,
                &Arc::default(),
                Vec::new(),
            ));
            for shard in &mut sim.shards {
                sim.dir.shards[usize::from(shard.sched_id)].mark_worker_started();
                shard.code_publication = Some(CodePublication {
                    coord: Arc::clone(&coord),
                    seen: 0,
                });
                shard.refresh_code_view();
            }
            let pool = Self {
                coord,
                shards: sim.shards,
                module,
            };
            (pool, pid)
        }

        /// Queues a purge step as `erts_internal:purge_module/2` does, and starts it.
        fn purge(&mut self, step: PurgeStep) -> CodeOpReceiptKey {
            let code = self.coord.latest();
            let receipt = CodeOpReceiptKey {
                caller: CodeOpReceiptKey::RUST_CALLER,
                op_id: code.alloc_code_op_id(),
                kind: CodeOpKind::Purge,
            };
            code.enqueue_code_op(StagedCodeOp::Purge {
                module: self.module,
                receipt,
                step,
            });
            self.service();
            receipt
        }

        fn acknowledge(&mut self, sched_id: usize) {
            self.coord.barrier.acknowledge(&mut self.shards[sched_id]);
        }

        fn service(&mut self) {
            pool_service_code_traps(&mut self.shards[0], &self.coord);
        }

        fn outcome(&self, receipt: CodeOpReceiptKey) -> Option<CodeOpOutcome> {
            let result = self.coord.latest().peek_code_op_outcome(receipt)?;
            Some(result.outcome)
        }
    }

    pub(super) fn waiting_module(atoms: &AtomTable) -> CodeModule {
        let insns = [Insn::pack_ri32(Opcode::BWait, 0, 0, 0)];
        let mut module = CodeModule::new(atoms.intern("held"), &insns, Arc::from([]), &[], 0);
        module.exports.insert((atoms.intern("wait"), 0), 0);
        module
    }

    /// A process that leaves after its new scheduler has looked, and before its old one
    /// does, is in neither scan.
    #[test]
    fn a_purge_asks_again_when_a_process_moved_between_the_scans() {
        let (mut pool, pid) = HandPool::with_old_code_in_use();
        let receipt = pool.purge(PurgeStep::Soft);
        let (_, slot_idx) = pool.coord.dir.slot_for_pid(pid).expect("live").route();
        pool.acknowledge(1);
        pool.shards[0].emigrate(slot_idx, 1);
        pool.acknowledge(0);
        pool.service();
        assert_eq!(pool.outcome(receipt), None, "both scans missed it");
        assert!(pool.coord.latest().old_id_of(pool.module).is_some());

        pool.acknowledge(0);
        pool.acknowledge(1);
        pool.service();
        assert_eq!(pool.outcome(receipt), Some(CodeOpOutcome::NotPurged));
        assert!(pool.coord.latest().old_id_of(pool.module).is_some());
    }

    /// A worker that answers a purge the VM's halt ended says nothing about the next one.
    #[test]
    fn a_late_answer_does_not_count_for_the_next_purge() {
        let (mut pool, _) = HandPool::with_old_code_in_use();
        pool.purge(PurgeStep::Soft);
        let (late_round, _) = pool.coord.barrier.take_request(0).expect("asked");
        pool.coord.halt(0);
        pool.coord
            .halt_status
            .store(NO_HALT_STATUS, Ordering::Release);

        let receipt = pool.purge(PurgeStep::Soft);
        pool.acknowledge(1);
        assert!(!pool.coord.barrier.answer(late_round, false));
        assert!(!pool.coord.barrier.ready.load(Ordering::Acquire));
        pool.service();
        assert_eq!(pool.outcome(receipt), None, "scheduler 0 has not looked");
        pool.acknowledge(0);
        pool.service();
        assert_eq!(pool.outcome(receipt), Some(CodeOpOutcome::NotPurged));
    }

    #[test]
    fn a_halt_reopens_code_prepared_for_a_purge() {
        let (mut pool, _) = HandPool::with_old_code_in_use();
        let receipt = pool.purge(PurgeStep::Prepare);
        pool.acknowledge(0);
        pool.acknowledge(1);
        pool.service();
        assert_eq!(pool.outcome(receipt), Some(CodeOpOutcome::PurgePrepared));
        assert!(pool.coord.latest().is_purging());

        pool.coord.halt(0);
        let code = pool.coord.latest();
        assert!(!code.is_purging());
        assert_eq!(code.purge_prepared(), None);
    }

    /// A module fetched while the VM halts is not loaded until the VM runs again.
    #[test]
    fn a_halt_during_an_autoload_leaves_it_for_later() {
        let (mut pool, _) = HandPool::with_old_code_in_use();
        let name = pool.coord.atoms.intern("on_load_ok");
        let coord = Arc::downgrade(&pool.coord);
        pool.coord
            .latest()
            .set_autoloader(Arc::new(move |_: &str, _: &[String]| {
                coord.upgrade().expect("in use").halt(0);
                let bytes =
                    include_bytes!("../../dreamvm-test-support/fixtures/on_load_ok.beam").to_vec();
                Some((bytes, "on_load_ok.beam".to_owned()))
            }));
        pool.shards[0].autoload_waiters.push((name, 0));
        pool.service();
        assert_eq!(pool.coord.halt_status.load(Ordering::Acquire), 0);
        let code = pool.coord.latest();
        assert!(code.get_active(name).is_none() && !code.has_pending_on_load(name));
        assert!(code.has_autoload_candidate(name));
        let state = pool.coord.lock();
        assert!(state.autoloading.is_empty() && state.on_loads.is_empty());
    }

    const ARITH_BEAM: &[u8] = include_bytes!("../../dreamvm-test-support/fixtures/arith.beam");

    /// `code:set_coverage_mode/1` applies to a load that has not been installed, whether it
    /// is queued or waits for a purge.
    #[test]
    fn a_queued_load_installs_with_the_live_load_options() {
        let (mut pool, _) = HandPool::with_old_code_in_use();
        let code = pool.coord.latest();
        let name = pool.coord.atoms.intern("arith");
        let queue = |op_id| {
            let options = code.load_options();
            let module = load_beam_module_with(ARITH_BEAM, &pool.coord.atoms, options);
            let receipt = CodeOpReceiptKey {
                caller: CodeOpReceiptKey::RUST_CALLER,
                op_id,
                kind: CodeOpKind::LoadBinary,
            };
            let source = ImageSource {
                bytes: ARITH_BEAM.to_vec(),
                options,
            };
            let module = Box::new(module.expect("decodes"));
            let image = StagedImage::DecodedFrom(module, source);
            code.enqueue_binary_load_for(name, image, None, Some(receipt));
            receipt
        };
        let queued = queue(code.alloc_code_op_id());
        let second = queue(code.alloc_code_op_id());
        let purging = queue(code.alloc_code_op_id());

        let has_coverage = |coord: &CodeCoordinator| {
            let current = coord.latest().get_active(name).cloned();
            current.expect("loaded").coverage.is_some()
        };
        code.set_coverage_mode(CoverageMode::Function);
        pool.service();
        assert_eq!(pool.outcome(queued), Some(CodeOpOutcome::Loaded));
        assert_eq!(pool.outcome(second), Some(CodeOpOutcome::Loaded));
        assert!(has_coverage(&pool.coord));
        assert_eq!(pool.outcome(purging), None, "waits for the purge");

        code.set_coverage_mode(CoverageMode::None);
        pool.acknowledge(0);
        pool.acknowledge(1);
        pool.service();
        assert_eq!(pool.outcome(purging), Some(CodeOpOutcome::Loaded));
        assert!(!has_coverage(&pool.coord));
    }

    #[test]
    fn an_in_flight_autoload_cannot_publish_after_code_server_handoff() {
        let (mut pool, _) = HandPool::with_old_code_in_use();
        let name = pool.coord.atoms.intern("arith");
        let coord = Arc::clone(&pool.coord);
        let code = coord.latest();
        code.arm_boot_handoff();
        let (fetching_tx, fetching) = std::sync::mpsc::channel();
        let (resume, resume_rx) = std::sync::mpsc::channel::<()>();
        let resume_rx = Mutex::new(resume_rx);
        code.set_autoloader(Arc::new(move |_: &str, _: &[String]| {
            fetching_tx.send(()).expect("test waits");
            resume_rx.lock().expect("one fetch").recv().expect("resume");
            Some((ARITH_BEAM.to_vec(), "first.beam".to_owned()))
        }));
        pool.shards[0].autoload_waiters.push((name, 0));
        std::thread::scope(|scope| {
            let service = scope.spawn(|| pool.service());
            fetching.recv().expect("fetch starts");
            {
                let _guard = coord.lock();
                assert!(coord.latest().hand_off_autoload());
            }
            resume.send(()).expect("fetch waits");
            service.join().expect("service returns");
        });
        assert!(coord.latest().get_active(name).is_none());
        assert_eq!(coord.latest().load_origin(name), None);
    }
}

#[cfg(test)]
mod sim_cluster_step_tests {
    use super::*;

    #[test]
    fn a_migrated_process_is_no_longer_in_flight() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut code = CodeServer::new();
        code.register_module(code_coordinator_tests::waiting_module(&atoms));
        let mut sim = SimCluster::with_code_and_atoms(2, 7, Arc::new(code), atoms);
        let pid = sim.spawn_beam_mfa("held", "wait", &[]);
        let (from, _) = sim.dir.slot_for_pid(pid).expect("live").route();
        assert_eq!(sim.try_migrate_actor(pid, 1 - from), Ok(true));
        let pool = MultiSchedulerPool::from_sim_cluster(sim, 400);
        let kill = DetachedTerm::immediate(RawWord::atom(pool.dir.atom_kill));
        assert!(pool.exit_external(pid, kill));
        assert!(pool.wait_until_idle(Duration::from_secs(5)));
    }

    /// The timer of a process that is gone wakes nobody, but time still moves on to the
    /// next one.
    #[test]
    fn a_step_reports_progress_while_later_timers_remain() {
        let mut sim = SimCluster::new(1, 7);
        let (_, gone, _) = sim.dir.reserve_pid_on(0);
        sim.dir.release_pid(gone);
        for delay_ms in [10, 20] {
            sim.shards[0].timer_wheel.schedule(delay_ms, gone.0);
        }
        assert!(sim.step_one_cluster_turn(100));
        assert_eq!(sim.virtual_ms, 10);
        assert!(!sim.step_one_cluster_turn(100));
        assert_eq!(sim.virtual_ms, 20);
    }
}

#[cfg(test)]
mod undistributed_send_tests {
    use super::*;
    use dreamvm_core_actor::MailboxQueue;

    /// With no distribution installed, `erlang:send/3` to `{Name, OtherNode}`, a
    /// remote pid or a remote alias answers `noconnect` when asked not to
    /// connect, leaving the `seq_trace` clock where it was, and `ok` otherwise.
    #[test]
    fn a_remote_send_without_distribution_honors_noconnect() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        assert!(dir.subsystems().is_none());
        let (_, self_pid, _) = dir.reserve_pid_local_or_round_robin(0);

        let mut heap = RegionOwner::with_capacity(256, 0);
        let module = CodeModule::new(1, &[], vec![], &[], 0);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut active_mod_id = 0u32;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let mut gates = 0u32;
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());
        let mut events = Vec::new();
        let mut env = InterpTurnEnv {
            self_pid,
            raising_bif: None,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reductions,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut young_stack_watermark,
            ic_table: &mut ic_table,
        };
        let mut kctx = KernelTurnCtx {
            dir: &dir,
            events: &mut events,
            terminate_self: None,
            trap_exit: &mut trap_exit,
            links: &mut links,
            monitored_by: &[],
            gates: &mut gates,
            default_young_cap: 256,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };

        let name = alloc_tuple_gc(
            &mut env,
            &[
                RawWord::atom(atoms.intern("registered_name")),
                RawWord::atom(atoms.intern("other@host")),
            ],
        );
        let pid =
            crate::beam_ops::alloc_external_pid_gc(&mut env, dreamvm_core_word::NodeSlot(1), 0);
        let alias = {
            let top = env.heap.young_top;
            env.heap.young[top] = RawWord(
                dreamvm_core_word::HeaderWord::new(
                    dreamvm_core_word::HeaderSubtag::ExternalId,
                    dreamvm_core_heap::etf_wire::EXT_KIND_REF,
                    1,
                )
                .0,
            );
            env.heap.young[top + 1] = RawWord(0);
            env.heap.young_top = top + 2;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        };
        let cold = ensure_cold_state(env.cold_suspended);
        cold.seq_reset_epoch = dir.seq_reset_epoch();
        cold.seq_token = Some(dreamvm_core_actor::ActorSeqToken {
            flags: 0,
            label: RawWord::small(0),
            serial: 0,
            sender: self_pid,
            lastcnt: 0,
        });
        for (what, dst) in [("name", name), ("pid", pid), ("alias", alias)] {
            for (noconnect, expected) in [(true, "noconnect"), (false, "ok")] {
                let clock = |env: &InterpTurnEnv<'_, '_>| {
                    env.cold_suspended.as_ref().map(|c| c.seq_trace_clock)
                };
                let before = clock(&env);
                let sent = emit_beam_send_with_opts(
                    &mut env,
                    Some(&mut kctx),
                    dst,
                    RawWord::small(1),
                    false,
                    noconnect,
                    false,
                )
                .expect("a remote send is not an error");
                assert_eq!(sent.status, expected, "{what}");
                if noconnect {
                    assert_eq!(clock(&env), before, "{what}: noconnect traced the send");
                } else {
                    assert_ne!(clock(&env), before, "{what}: the send was not traced");
                }
            }
        }
    }
}

#[cfg(test)]
mod exec_cluster_followup_tests {
    use super::*;
    use dreamvm_core_actor::{AsyncActorBody, AsyncPoll, AsyncTurnCtx, ProcessLimit};
    use dreamvm_core_code::{CodeModule, NUM_F_REGS};

    struct ReadyBody;

    impl AsyncActorBody for ReadyBody {
        fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            AsyncPoll::Ready(RawWord::small(0))
        }
    }

    fn directory(schedulers: usize) -> (Arc<AtomTable>, Arc<PidSlotDirectory>) {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            schedulers,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        (atoms, dir)
    }

    fn inbox_of(dir: &PidSlotDirectory, pid: RawWord) -> Vec<SignalEnvelope> {
        let mut inbox = Vec::new_in(OriginAlloc::new());
        dir.slot_for_pid(pid)
            .expect("reserved slot")
            .drain_into(&mut inbox);
        inbox.into_iter().collect()
    }

    /// A foreign `process_info(Pid, backtrace)` that overflows the target's young heap
    /// is answered without collecting the target, and leaves its heap and its
    /// `gc_delayed` flag as they were.
    #[test]
    fn a_foreign_backtrace_inspection_that_overflows_leaves_the_target_untouched() {
        for delayed_before in [false, true] {
            let (atoms, dir) = directory(1);
            let (_, target, _) = dir.reserve_pid_on(0);
            let (_, requester, _) = dir.reserve_pid_on(0);
            let module = Arc::new(CodeModule::new(1, &[], vec![], &[], 0));
            let mut actor = Actor::new_beam(target, module, 16, 0);
            // A full young heap: every allocation of the answer spills.
            actor.exec.heap.young_top = actor.exec.heap.young.len();
            ensure_cold_state(&mut actor.exec.cold_suspended).gc_delayed = delayed_before;
            let top = actor.exec.heap.young_top;
            let collections = actor.exec.heap.gc_count;

            let mut xregs = XRegFile::new();
            let mut fregs = [0.0f64; NUM_F_REGS];
            let cs = CodeServer::new();
            let mut wheel = LocalTimerWheel::new(0);
            let mut outbox = Vec::new();
            let scope = SignalScope {
                xregs: &mut xregs,
                fregs: &mut fregs,
                code_server: &cs,
                atoms: &atoms,
                dir: &dir,
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                young_cap: 16,
                old_cap: 0,
            };
            let ask = ProcessInfoAsk {
                requester,
                items: DetachedTerm::immediate(RawWord::atom(atoms.intern("backtrace"))),
                arity: 2,
            };
            answer_process_info(&mut actor, ask, scope, false);

            assert_eq!(
                actor.exec.heap.gc_count, collections,
                "answering must not collect the target (delayed before: {delayed_before})"
            );
            assert_eq!(
                actor.exec.heap.young_top, top,
                "the answer's scratch is rewound (delayed before: {delayed_before})"
            );
            assert_eq!(
                actor
                    .exec
                    .cold_suspended
                    .as_ref()
                    .map(|cold| cold.gc_delayed),
                Some(delayed_before),
                "the delay flag is restored"
            );
            let reply = inbox_of(&dir, requester)
                .into_iter()
                .find_map(|sig| match sig {
                    SignalEnvelope::ProcessInfoReply { result } => Some(result),
                    _ => None,
                })
                .expect("the request is answered");
            assert_ne!(
                reply.as_atom(),
                Some(ATOM_BADARG),
                "the backtrace is answered, not refused"
            );
        }
    }

    fn restored_input(slot_idx: u32, module: &Arc<CodeModule>) -> RestoredActorInput {
        RestoredActorInput {
            sched_id: 0,
            slot_idx,
            generation: 0,
            initial_call: None,
            pid: RawWord::local_pid(0, 0, slot_idx),
            status: ActorStatus::WaitingRecv,
            trap_exit: false,
            gates: 0,
            pc: 0,
            reds: 4000,
            total_reds: 0,
            timer_remaining_ms: None,
            reply_alias_token: 0,
            msg_head: 0,
            save_cursor: 0,
            x: [RawWord::NIL; 6],
            y_top: 0,
            x_live: 0,
            x_ext: Vec::new(),
            old_space: dreamvm_core_heap::region::OldSpace::Owned(Vec::new_in(OriginAlloc::new())),
            bins: Vec::new(),
            cold_carriers: Vec::new(),
            group_leader: RawWord::NIL,
            process_dict: Vec::new(),
            mailbox_entries: Vec::new(),
            mailbox_markers: [dreamvm_core_actor::RecvMarkerSlot::default();
                dreamvm_core_actor::RECV_MARKER_SLOTS],
            mailbox_unread_count: 0,
            mailbox_prio_count: 0,
            monitors: Vec::new(),
            links: Vec::new(),
            module: Arc::clone(module),
            active_mod_id: 0,
            call_frames: Vec::new(),
            catch_frames: Vec::new(),
            saved_words: Vec::new(),
            cold_meta: None,
        }
    }

    /// A match context on a later resident's heap refuses the capture before an earlier
    /// resident is compacted.
    #[test]
    fn a_late_live_match_context_refuses_the_capture_before_any_resident_moves() {
        let mut sim = SimCluster::new(1, 0);
        let module = Arc::new(CodeModule::new(1, &[], vec![], &[], 0));
        sim.restore_snapshot_actors(
            vec![restored_input(1, &module), restored_input(2, &module)],
            &[],
        )
        .expect("two waiting residents restore");

        // Resident 1 is valid and carries unreachable words a compaction would drop.
        let first = sim.shards[0].slots[1].as_mut().expect("first resident");
        let garbage = first.exec.heap.alloc_young(2);
        first.exec.heap.young[garbage] = RawWord::small(1);
        first.exec.heap.young[garbage + 1] = RawWord::small(2);
        let first_top = first.exec.heap.young_top;
        assert!(first_top > 0);

        // Resident 2 holds a match context in a register.
        let second = sim.shards[0].slots[2].as_mut().expect("second resident");
        let ctx = second.exec.heap.alloc_young(4);
        second.exec.heap.young[ctx] = RawWord::match_ctx_header();
        second.exec.heap.young[ctx + 1] = RawWord::small(0);
        second.exec.heap.young[ctx + 2] = RawWord::small(0);
        second.exec.heap.young[ctx + 3] = RawWord::small(0);
        second.hot.x[0] = RawWord::direct(TAG_BOXED, SPACE_YOUNG, ctx);
        let second_pid = second.hot.pid;
        let second_top = second.exec.heap.young_top;

        let Err(err) = sim.compact_and_export_snapshot_actors() else {
            panic!("a live match context refuses the capture");
        };
        assert!(
            matches!(
                err,
                SnapshotActorError::LiveMatchContextOnHeap { pid, word_idx }
                    if pid == second_pid && word_idx == ctx
            ),
            "{err:?}"
        );
        let first = sim.shards[0].slots[1].as_ref().expect("first resident");
        assert_eq!(
            first.exec.heap.young_top, first_top,
            "the earlier resident is not compacted"
        );
        assert_eq!(first.exec.heap.old_used(), 0);
        let second = sim.shards[0].slots[2].as_ref().expect("second resident");
        assert_eq!(second.exec.heap.young_top, second_top);
    }

    /// Stale link requests answer as one history: an older unfolded tail first, then the
    /// signals queued since, with one `noproc` exit per linker until it unlinks.
    #[test]
    fn stale_links_split_across_an_exit_answer_in_causal_order() {
        let mut sim = SimCluster::new(1, 0);
        let module = Arc::new(CodeModule::new(1, &[], vec![], &[], 0));
        sim.restore_snapshot_actors(vec![restored_input(1, &module)], &[])
            .expect("a waiting resident restores");
        let exiting = RawWord::local_pid(0, 0, 1);
        let (_, repeats, _) = sim.dir.reserve_pid_on(0);
        let (_, relinks, _) = sim.dir.reserve_pid_on(0);
        let (_, once, _) = sim.dir.reserve_pid_on(0);

        // Older, never folded: `repeats` links, `relinks` links then unlinks.
        let mut unfolded = Vec::new_in(OriginAlloc::new());
        unfolded.push(SignalEnvelope::Link { from: repeats });
        unfolded.push(SignalEnvelope::Link { from: relinks });
        unfolded.push(SignalEnvelope::Link { from: once });
        unfolded.push(SignalEnvelope::Unlink {
            from: relinks,
            unlink_id: 0,
        });
        // Newer, still queued: `repeats` links again, `relinks` links again.
        for from in [repeats, relinks] {
            assert!(sim.dir.send_signal(exiting, SignalEnvelope::Link { from }));
        }

        sim.shards[0].terminate_actor_answering(
            1,
            false,
            None,
            None,
            DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
            unfolded,
        );

        let noproc = sim.dir.atom_noproc;
        let exits = |pid: RawWord| {
            inbox_of(&sim.dir, pid)
                .into_iter()
                .filter(|sig| {
                    matches!(
                        sig,
                        SignalEnvelope::Exit { from, reason, linked: true, .. }
                            if *from == exiting && reason.as_atom() == Some(noproc)
                    )
                })
                .count()
        };
        assert_eq!(exits(repeats), 1, "a repeated stale link is answered once");
        assert_eq!(
            exits(relinks),
            2,
            "a link after an unlink is answered again, in causal order"
        );
        assert_eq!(exits(once), 1);
    }

    /// Atom exit reasons differ as crash kinds; the data inside a compound reason does not.
    #[test]
    fn crash_fingerprints_tell_atom_reasons_apart() {
        let frames = ["m:f/1", "m:g/0"];
        let fingerprint = |summary: &str, atom: bool| {
            crash_fingerprint(crash_reason_class(summary, atom), frames.into_iter())
        };
        assert_ne!(
            fingerprint("foo bar", true),
            fingerprint("foo baz", true),
            "distinct atoms are distinct crashes"
        );
        assert_eq!(
            fingerprint("{badmatch, 1}", false),
            fingerprint("{badmatch, 2}", false),
            "a compound reason is classed by its leading token"
        );
        assert_ne!(
            fingerprint("foo bar", true),
            crash_fingerprint(crash_reason_class("foo bar", true), ["m:f/1"].into_iter()),
            "the frame spine counts"
        );
    }

    /// Host spawns refuse at the process limit and admit again once a slot is free, in
    /// the simulator and in the pool, for BEAM and Rust async homes alike.
    #[test]
    fn host_spawns_refuse_then_admit_for_every_home_and_scheduler_mode() {
        let limit = ProcessLimit::from_request(ProcessLimit::MIN_REQUEST).unwrap();

        let mut sim = SimCluster::new(1, 0);
        sim.dir.set_process_limit(limit);
        let held: Vec<RawWord> = (0..limit.reported())
            .map(|_| {
                sim.dir
                    .try_reserve_pid_round_robin()
                    .expect("below limit")
                    .1
            })
            .collect();
        let live = sim.dir.process_count();
        assert_eq!(
            sim.try_spawn_beam_mfa("erlang", "self", &[]),
            Err(SpawnRefusal::ProcessLimit)
        );
        assert_eq!(
            sim.try_spawn_rust_async(Box::new(ReadyBody)),
            Err(SpawnRefusal::ProcessLimit)
        );
        assert_eq!(sim.dir.process_count(), live, "refusals create nothing");
        sim.dir.release_pid(held[0]);
        assert!(sim.try_spawn_rust_async(Box::new(ReadyBody)).is_ok());
        sim.dir.release_pid(held[1]);
        assert!(sim.try_spawn_beam_mfa("erlang", "self", &[]).is_ok());

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut pool = MultiSchedulerPool::new(1, Arc::new(CodeServer::new()), atoms, 32);
        pool.dir.set_process_limit(limit);
        let held: Vec<RawWord> = (0..limit.reported())
            .map(|_| {
                pool.dir
                    .try_reserve_pid_round_robin()
                    .expect("below limit")
                    .1
            })
            .collect();
        let live = pool.dir.process_count();
        assert_eq!(
            pool.try_spawn_beam_mfa("erlang", "self", &[]),
            Err(SpawnRefusal::ProcessLimit)
        );
        assert_eq!(
            pool.try_spawn_rust_async(Box::new(ReadyBody)),
            Err(SpawnRefusal::ProcessLimit)
        );
        assert_eq!(pool.dir.process_count(), live, "refusals create nothing");
        pool.dir.release_pid(held[0]);
        assert!(pool.try_spawn_rust_async(Box::new(ReadyBody)).is_ok());
        pool.dir.release_pid(held[1]);
        assert!(pool.try_spawn_beam_mfa("erlang", "self", &[]).is_ok());
        assert_eq!(pool.shutdown_and_join(), 0, "no scheduler thread panicked");
    }

    /// A poisoned result store still takes a terminal record and still cleans up.
    #[test]
    fn a_poisoned_result_store_still_publishes_and_cleans_up() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut pool = MultiSchedulerPool::new(1, Arc::new(CodeServer::new()), atoms, 32);
        let results = Arc::clone(&pool.results);
        let poisoner = std::thread::spawn(move || {
            let _held = results.lock().unwrap();
            panic!("poison the result store");
        });
        assert!(poisoner.join().is_err());
        assert!(pool.results.is_poisoned());

        let pid = pool.spawn_rust_async(Box::new(ReadyBody));
        assert!(pool.wait_for_target_or_halt(pid, Duration::from_secs(10)));
        assert!(
            pool.has_completed_record(pid),
            "the terminal record is published through the poison"
        );
        pool.discard_completed_record(pid);
        assert!(!pool.has_completed_record(pid));
        let second = pool.spawn_rust_async(Box::new(ReadyBody));
        assert!(pool.wait_for_target_or_halt(second, Duration::from_secs(10)));
        pool.clear_completed_records();
        assert!(!pool.has_completed_record(second));
        assert_eq!(pool.shutdown_and_join(), 0, "no scheduler thread panicked");
    }
}
