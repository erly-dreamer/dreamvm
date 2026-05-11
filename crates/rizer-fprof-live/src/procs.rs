//! `FprofProcs` -- the process-set argument for `fprof:trace/1 start`.

use rizer_symbols::Pid;

/// Specifies which processes to trace when starting fprof.
///
/// Maps to the `{procs, PidSpec}` option of `fprof:trace([start, ...])`.
///
/// | Variant            | OTP wire shape                        |
/// |--------------------|---------------------------------------|
/// | `CallerSpawned`    | (option omitted; fprof default)       |
/// | `All`              | `{procs, all}`                        |
/// | `Existing`         | `{procs, existing}`                   |
/// | `New`              | `{procs, new}`                        |
/// | `Listed(pids)`     | `{procs, [Pid, ...]}`                 |
///
/// `All` is the most useful for cross-process profiling: it traces every
/// process alive on the node at the time tracing starts, plus all
/// subsequently spawned processes (via the `set_on_spawn` trace flag
/// that fprof sets automatically).
///
/// `CallerSpawned` matches fprof's own default: the calling process on
/// the remote node (the RPC worker dispatched by rex) plus all processes
/// it spawns. For most tool-builder use cases this means the rex worker
/// is traced, which is typically not what you want. Use `All` for
/// node-wide profiling.
///
/// References (`~/github/erlang/otp/lib/tools/src/fprof.erl`):
/// - `pid_spec()` type (line 500): `pid() | atom()`.
/// - `trace_option()` type (line 502): `{procs, pid_spec()}` or
///   `{procs, [pid_spec()]}`.
/// - `trace/1` (line 896): procs option handling (lines 931-940).
/// - `erlang:trace/3` `PidSpec` atoms: `all`, `existing`, `new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofProcs {
    /// Trace the RPC caller process and its spawned descendants only.
    ///
    /// This is fprof's built-in default when no `{procs, ...}` option
    /// is given. It traces the rex RPC worker dispatched to serve this
    /// call, which is usually not the target of interest for application
    /// profiling. Provided for completeness; `All` is the more useful
    /// default for tool builders.
    CallerSpawned,

    /// Trace all processes currently running on the remote node.
    ///
    /// Maps to `{procs, all}`. Includes all processes alive at the
    /// moment tracing starts, and all subsequently spawned processes
    /// via the automatic `set_on_spawn` flag fprof sets.
    All,

    /// Trace only processes that exist at the moment tracing starts.
    ///
    /// Maps to `{procs, existing}`. Does not trace newly spawned
    /// processes after tracing begins.
    Existing,

    /// Trace only processes spawned after tracing starts.
    ///
    /// Maps to `{procs, new}`. Useful when you want to profile
    /// work done in fresh processes without capturing background
    /// activity in long-lived processes.
    New,

    /// Trace a specific list of processes identified by pid.
    ///
    /// Maps to `{procs, [Pid, ...]}`. Use when you know the exact
    /// remote pids to trace (e.g. obtained via a prior RPC discovery
    /// step).
    Listed(Vec<Pid>),
}
