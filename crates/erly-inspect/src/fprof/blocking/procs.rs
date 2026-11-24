//! `FprofProcs`: the process-set argument for `fprof:trace/1 start`.

use erly_symbols::Pid;

/// Identity of the fprof server process in a `ServerDown` error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofServerIdentity {
    /// The server process died during the call.
    Pid(Box<Pid>),
    /// The server was never registered (`whereis(fprof_server)` returned `undefined`).
    NotRegistered,
}

impl FprofServerIdentity {
    /// Construct a [`FprofServerIdentity::Pid`] from an owned [`Pid`].
    pub fn pid(pid: Pid) -> Self {
        Self::Pid(Box::new(pid))
    }
}

/// Outcome of `FprofClient::start` (and the tokio sibling).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofStartOutcome {
    /// The server was freshly spawned and registered (`{ok, Pid}`).
    Started(Box<Pid>),
    /// A server was already registered; `start/0` was a no-op.
    AlreadyStarted(Box<Pid>),
}

impl FprofStartOutcome {
    /// The live fprof server pid, regardless of which arm fired.
    pub fn pid(&self) -> &Pid {
        match self {
            FprofStartOutcome::Started(pid) | FprofStartOutcome::AlreadyStarted(pid) => pid,
        }
    }

    /// Whether this outcome is the fresh-start arm (`{ok, Pid}`).
    pub fn is_started(&self) -> bool {
        matches!(self, FprofStartOutcome::Started(_))
    }
}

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
/// References (`fprof.erl`):
/// - `pid_spec()` type: `pid() | atom()`.
/// - `trace_option()` type: `{procs, pid_spec()}` or
///   `{procs, [pid_spec()]}`.
/// - `trace/1`: procs option handling.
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
