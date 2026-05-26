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
//! # Signal handling at v0.2
//!
//! At v0.2 the signal queue is a simple synchronous dispatch: signals (exit,
//! DOWN) are applied immediately at the point where `exit_process` /
//! `propagate_exit` are called. The full OTP-faithful signal queue (a separate
//! FIFO per process, drained at receive boundaries with the correct
//! `handle_exit_signal` preemption semantics from `erl_proc_sig_queue.c`) is
//! a v0.3+ concern requiring the scheduler infrastructure to be in place.
//! The deferred scope-doc entry records the concrete engineering reason.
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pid_gen;
mod process;
mod signals;
mod table;

pub use pid_gen::PidGenerator;
pub use process::{Process, ProcessFlags, ProcessPriority, ProcessStatus, SpawnIntent, SpawnOpts};
pub use signals::{ExitReason, MonitorRef, SignalDispatch};
pub use table::ProcessTable;
