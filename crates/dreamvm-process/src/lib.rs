//! `dreamvm-process` -- spawn / link / monitor / exit / hibernate process lifecycle.
//!
//! # What this crate is
//!
//! The BEAM-compatible process lifecycle for DREAM. Owns spawn, link, monitor,
//! exit, and hibernate: everything that makes a DREAM process a first-class BEAM
//! process. PID identity wraps `erly_symbols::Pid` per ADR 0004; DREAM does not
//! fork PID identity.
//!
//! # Architecture
//!
//! At v0.2 the process model is kept separate from `dreamvm-interp::ProcessImpl`
//! for a clean layering reason: `dreamvm-process` is layer 6 and `dreamvm-interp`
//! is layer 7. `ProcessImpl<P>` (the interpreter's execution state) depends on
//! `dreamvm-process` (it holds a `Pid` today), not the other way around.
//!
//! The scheduler (`dreamvm-sched`, B2, layer 7) composes both: it holds
//! `dreamvm-process::Process` for lifecycle state and
//! `dreamvm-interp::ProcessImpl<P>` for execution state in the same per-process
//! slot. This is the "separate structs that the scheduler composes" shape rather
//! than a merged super-struct -- it keeps each struct in its natural layer and
//! avoids a circular dependency.
//!
//! The integration trait for runtime hooks (`set_exception`, `charge_reductions`)
//! lives in `dreamvm-interp::ProcessImpl<P>` directly, because that is where the
//! interpreter's exception and reduction state lives. B3 (`dreamvm-bif-erlang`
//! rewrite) will use those methods on the interpreter type. They are not surfaced
//! here, which is correct: `dreamvm-process` does not need to know about the
//! interpreter's execution registers to manage the process lifecycle.
//!
//! # Signal handling
//!
//! Each `Process` carries a single arrival-ordered `Inbox` (`inbox` module)
//! holding messages and typed signals (`Exit`, `Down`, `Monitor`, `Link`,
//! `Unlink`) in one queue. Signals arrive via `Process::push_signal` and are
//! drained preemptively by the interpreter at `LoopRec` dispatch boundaries
//! before the message scan, folding a converted signal-message in at its
//! arrival slot (not the tail) so signals and messages interleave in arrival
//! order -- matching OTP's single outer queue. Signal conversion rules (EXIT
//! message construction, DOWN delivery, monitor/link table updates) are
//! applied per `erl_proc_sig_queue.c`. The `Signal` enum + its drain decision
//! tables live in the `signal_queue` module.
//!
//! # BEAM-compat citation
//!
//! Link/monitor signal semantics are modelled on OTP's
//! `erts/emulator/beam/erl_proc_sig_queue.c`:
//! - `handle_exit_signal` (line 4633) -- trap_exit flag check, EXIT message
//!   construction `{EXIT, From, Reason}` (line 1762), DOWN message construction
//!   `{DOWN, Ref, process, From, Reason}` (line 1767).
//! - `F_TRAP_EXIT` flag definition -- `erl_process.h` line 1643.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-process.md`.

#![cfg_attr(not(feature = "unsafe-arena"), forbid(unsafe_code))]

pub mod alias_registry;
pub mod inbox;
pub mod inbox_directory;
pub mod live_set;
pub mod name_registry;
mod pid_gen;
mod process;
pub mod process_bif;
pub mod signal_queue;
mod signals;
mod table;

pub use alias_registry::{AliasRegistry, AliasTarget, CompletionSender, SharedAliasRegistry};
// Re-exported: `KernelMask` is already part of the public API via the
// `ProcessFlags::kernel_mask` field; naming the PG/NODES/SIGNALS bits (e.g. from
// the scheduler's fiber effect arms) should not require a `dreamvm-bif-traits`
// edge on every consumer.
pub use dreamvm_bif_traits::KernelMask;
pub use inbox::{Inbox, InboxEntry, StagedEntry, StagedMsgToken, StagedSignal, TakeMatching};
pub use live_set::{LiveSet, SharedLiveSet};
pub use name_registry::{NameRegistry, SharedNameRegistry};
pub use pid_gen::PidGenerator;
pub use process::{
    CodePin, DebugFuture, ExitStatusReason, FiberCallTarget, FiberDeliver, FiberPark,
    GcInfoSnapshot, MailboxAwaitResolution, MailboxAwaitState, MonitorNodesOpts, MsgToken,
    NodeTypeOpt, PendingApplyFun, PendingIntrospect, PendingPurgeScan, Process, ProcessFlags,
    ProcessPriority, ProcessStatus, PurgeReturnShape, SeqTraceToken, SpawnDefaults,
    SpawnDefaultsStore, SpawnIntent, SpawnOpts, TrapFuture, WaitSignal, clear_scheduler_bindings,
    record_scheduler_binding, scheduler_bind_type_atom_name, scheduler_bind_type_is_set,
    scheduler_bindings, set_scheduler_bind_type, set_time_warp_mode, set_trace_control_word,
    time_warp_mode_atom_name, trace_control_word,
};
pub use process_bif::{ProcessBifFn, ProcessBifRegistration};
pub use signal_queue::{MonitorObject, Signal, SystemTaskKind};
pub use signals::{ExitDelivery, ExitReason, MonitorRef, SignalDispatch};
pub use table::{
    DistExitTarget, DistSendTarget, DistSpawnOutcome, DistSpawnReplyState, FastSend, LocalPidKey,
    NameRegError, PendingDistDemonitor, PendingDistExit, PendingDistLink, PendingDistLinkExit,
    PendingDistMonitor, PendingDistNameMonitorBind, PendingDistSend, PendingDistSpawnReply,
    PendingDistSpawnRequest, PendingDistUnlink, ProcessSnapshot, ProcessTable, RegName, SendError,
    SpawnLimitError,
};
