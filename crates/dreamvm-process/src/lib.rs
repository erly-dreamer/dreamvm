//! BEAM process lifecycle and process-to-process coordination.
//!
//! # What this crate is
//!
//! This crate owns each process's lifecycle record, heap, unified inbox, flags,
//! links, monitors, timers, and native park state. It also provides the
//! per-scheduler [`ProcessTable`] that coordinates spawn, delivery, migration,
//! names, aliases, and exit cleanup.
//!
//! # Architecture
//!
//! Each scheduler owns one process table containing the [`Process`] records
//! resident on that scheduler. Sibling tables share node-wide registries and a
//! stable inbox directory, while mutable lifecycle state stays with its owning
//! scheduler. Migration moves a process record by value between tables.
//!
//! Interpreter registers, instruction pointers, and call stacks live in
//! `dreamvm-interp`; run queues and asynchronous drivers live in
//! `dreamvm-sched`. Keeping those concerns above this sans-I/O layer also lets
//! the native-process runtime reuse the same process ownership model.
//!
//! # Signal handling
//!
//! Each [`Process`] carries a single arrival-ordered [`Inbox`] (`inbox` module)
//! holding messages and typed signals (`Exit`, `Down`, `Monitor`, `Link`,
//! `Unlink`) in one queue. Signals arrive via `Process::push_signal` and are
//! drained preemptively by the interpreter at `LoopRec` dispatch boundaries
//! before the message scan, folding a converted signal-message in at its
//! arrival slot (not the tail) so signals and messages interleave in arrival
//! order -- matching OTP's single outer queue. Signal conversion rules (EXIT
//! message construction, DOWN delivery, monitor/link table updates) are
//! applied per `erl_proc_sig_queue.c`. The [`Signal`] enum and its drain decision
//! tables live in the `signal_queue` module.
//!
//! PID and reference identity comes from `erly-symbols`; `dreamvm-term` supplies
//! the packed in-VM representation. DREAM does not define parallel identity
//! types (ADR 0004).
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
mod dist_spawn_cleanup_limit;
pub mod inbox;
pub mod inbox_directory;
pub mod live_set;
pub mod name_registry;
mod pending;
mod pending_work_limits;
mod pid_gen;
mod process;
pub mod process_bif;
mod process_limit;
pub mod signal_queue;
mod signals;
mod table;

pub use alias_registry::{AliasRegistry, AliasTarget, CompletionSender, SharedAliasRegistry};
pub use dist_spawn_cleanup_limit::{
    DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError,
};
// Re-exported: `KernelMask` is already part of the public API via the
// `ProcessFlags::kernel_mask` field; naming the PG/NODES/SIGNALS bits (e.g. from
// the scheduler's fiber effect arms) should not require a `dreamvm-bif-traits`
// edge on every consumer.
pub use dreamvm_bif_traits::KernelMask;
pub use inbox::{Inbox, InboxEntry, StagedEntry, StagedMsgToken, StagedSignal, TakeMatching};
pub use live_set::{LiveSet, SharedLiveSet};
pub use name_registry::{NameRegistry, SharedNameRegistry};
#[doc(hidden)]
pub use pending::{PendingMessage, PendingMessageTracker};
pub use pending_work_limits::{
    PendingWorkDefaultsStore, PendingWorkKind, PendingWorkLimit, PendingWorkLimitError,
    PendingWorkLimits,
};
pub use pid_gen::PidGenerator;
pub use process::{
    AliasMonitorMode, CodePin, DebugFuture, ExitStatusReason, FiberCallTarget, FiberDeliver,
    FiberPark, GcInfoSnapshot, GcRequest, MailboxAwaitResolution, MailboxAwaitState,
    MonitorNodesOpts, MsgToken, NodeTypeOpt, PendingApplyFun, PendingIntrospect,
    PendingPurgeCompletion, PendingPurgeScan, PendingSystemCodeCheck, PendingSystemGc,
    PortMonitorOut, Process, ProcessFlags, ProcessPriority, ProcessStatus, PurgeReturnShape,
    SeqTraceToken, SpawnDefaults, SpawnDefaultsStore, SpawnIntent, SpawnOpts, TrapFuture,
    WaitSignal, clear_scheduler_bindings, record_scheduler_binding, scheduler_bind_type_atom_name,
    scheduler_bind_type_is_set, scheduler_bindings, set_scheduler_bind_type, set_time_warp_mode,
    set_trace_control_word, time_warp_mode_atom_name, trace_control_word,
};
pub use process_bif::{ProcessBifFn, ProcessBifRegistration};
#[doc(hidden)]
pub use process_limit::{ProcessAdmissionHandle, ProcessAdmissionPermit};
pub use process_limit::{ProcessLimit, ProcessLimitError};
pub use signal_queue::{MonitorObject, Signal, SystemTaskKind};
pub use signals::{ExitDelivery, ExitReason, MonitorRef, SignalDispatch};
/// Rustler `enif_send` prepare/trace/commit compatibility token.
///
/// DREAM-native code should use [`ProcessTable::deliver_send`] for BEAM send
/// semantics or the public native-process messaging APIs.
#[doc(hidden)]
pub use table::PreparedNifSend;
pub use table::{
    DistExitTarget, DistSendTarget, DistSpawnCleanupRegistry, DistSpawnCleanupState,
    DistSpawnLinkOutcome, DistSpawnOutcome, DistSpawnReplyAction, DistSpawnReplyInput,
    DistSpawnReplyOutcome, DistSpawnReplyState, FastSend, LocalPidKey, MigratingProcess,
    NameRegError, OffVmRemoteAction, OffVmRemoteChannelTarget, PendingDistDemonitor,
    PendingDistExit, PendingDistLink, PendingDistLinkExit, PendingDistMonitor,
    PendingDistNameMonitorBind, PendingDistRelationshipNoproc, PendingDistSend,
    PendingDistSpawnLink, PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink,
    PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor, ProcessSnapshot,
    ProcessTable, RegName, SendError, SpawnLimitError,
};
