//! Public value types: [`MsaccData`], [`MsaccThread`],
//! [`MsaccKind`], [`MsaccThreadType`], [`MsaccState`],
//! [`MsaccCounter`].

/// A parsed msacc result.
///
/// One [`MsaccThread`] per thread the runtime accounted for. Order
/// follows the source term (which is the order
/// `erlang:statistics(microstate_accounting)` returned).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MsaccData {
    pub(crate) kind: MsaccKind,
    pub(crate) threads: Vec<MsaccThread>,
}

impl MsaccData {
    /// Form of the data: raw counters or percentage stats.
    pub fn kind(&self) -> MsaccKind {
        self.kind
    }

    /// All threads in source order.
    pub fn threads(&self) -> &[MsaccThread] {
        &self.threads
    }

    /// Programmatic constructor for downstream simulators / test
    /// harnesses. For parsed data, prefer [`crate::parse_bytes`] /
    /// [`crate::parse_term`].
    pub fn new(kind: MsaccKind, threads: Vec<MsaccThread>) -> Self {
        Self { kind, threads }
    }
}

/// Which msacc form produced the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccKind {
    /// Raw `erlang:statistics(microstate_accounting)` form. Counter
    /// values are microseconds-since-reset.
    Data,
    /// Computed `msacc:stats/0,2` form. Counter values are
    /// percentages, with a per-thread `system` field.
    Stats,
}

/// One thread's accounting entry.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MsaccThread {
    /// Thread category (scheduler, async, ...).
    pub thread_type: MsaccThreadType,
    /// Thread / scheduler identifier. `None` for type-merged entries
    /// produced by `msacc:stats(type, Data)` (OTP strips the `id` key via
    /// `maps:remove(id, M0)` at `msacc.erl:443,469`); `Some` for all
    /// per-thread entries from `msacc:stats/0` and `msacc:stats(realtime/runtime, _)`.
    pub id: Option<u32>,
    /// Per-thread system percentage. `Some` only when
    /// [`MsaccData::kind`] is [`MsaccKind::Stats`].
    pub system_percent: Option<f64>,
    /// Per-state counter cells. Order follows the source map's
    /// iteration order (which is hash-bucket order in OTP, not
    /// guaranteed lex; consumers that want lex order sort
    /// themselves).
    pub counters: Vec<(MsaccState, MsaccCounter)>,
}

/// Thread categories per
/// `lib/runtime_tools/src/msacc.erl::msacc_type/0` (line 130).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccThreadType {
    /// Auxiliary thread.
    Aux,
    /// Async thread (used by drivers and NIFs that opt into the
    /// async thread pool).
    Async,
    /// Dirty CPU scheduler.
    DirtyCpuScheduler,
    /// Dirty I/O scheduler.
    DirtyIoScheduler,
    /// Poll thread.
    Poll,
    /// Normal scheduler.
    Scheduler,
}

/// Microstates per
/// `lib/runtime_tools/src/msacc.erl::msacc_state/0` (line 138).
///
/// Closed enum: the 15-state OTP 28 catalogue is the complete set. An
/// unknown wire atom returns `Err(MsaccError::InvalidShape)` rather than
/// being silently wrapped. When OTP adds a state, bump `mise.toml`,
/// regenerate oracles, and add the variant here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccState {
    /// Time spent inside the memory allocator.
    Alloc,
    /// Time inside the auxiliary thread.
    Aux,
    /// Time inside a built-in function.
    Bif,
    /// Time spent busy-waiting before going to sleep.
    BusyWait,
    /// Time inside the I/O check (poll) routines.
    CheckIo,
    /// Time executing emulator instructions outside other states.
    Emulator,
    /// Time inside ETS operations.
    Ets,
    /// Time spent in incremental garbage collection.
    Gc,
    /// Time spent in a fullsweep garbage collection.
    ///
    /// Wire atom is `"gc_full"` (from `erts/emulator/beam/erl_msacc.h:119`
    /// C string table entry at index 8). The Erlang type spec in
    /// `msacc.erl:138` documents `gc_fullsweep`, which is a doc-layer
    /// artifact and disagrees with the C source; the C source is
    /// authoritative for wire data.
    GcFullsweep,
    /// Time inside a NIF (native implemented function).
    Nif,
    /// Time the runtime could not classify into another state.
    Other,
    /// Time spent driving port operations.
    Port,
    /// Time spent sending messages.
    Send,
    /// Time the thread was sleeping.
    Sleep,
    /// Time spent processing timer events.
    Timers,
}

/// One counter cell. The variant carried matches the surrounding
/// [`MsaccData::kind`].
///
/// The `WithCount` variants appear only when OTP is compiled with
/// `ERTS_MSACC_STATE_COUNTERS` defined (`erl_msacc.c:190-194`). Standard
/// `ERTS_ENABLE_MSACC=1` builds emit `Microseconds` / `Percent`; the
/// `mise.toml`-pinned toolchain uses the standard build. The `WithCount`
/// variants are decoded from constructed-input tests because they require
/// a custom OTP build (see the "Deferred" section in the scope doc).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccCounter {
    /// Raw microseconds-since-reset for the state, from
    /// `erlang:statistics(microstate_accounting)`. Standard build shape.
    Microseconds(u64),
    /// Raw microseconds plus a state-transition count, from
    /// `erlang:statistics(microstate_accounting)` on an OTP build with
    /// `ERTS_MSACC_STATE_COUNTERS` defined. The ERTS C layer emits a
    /// `{PerfCount, StateCount}` 2-tuple (`erl_msacc.c:191-194`);
    /// `msacc:stats/0` converts `PerfCount` to microseconds before wrapping
    /// (`msacc.erl:308-312`).
    MicrosecondsWithCount {
        /// Microseconds-since-reset for the state.
        us: u64,
        /// State-transition count for the state.
        count: u64,
    },
    /// `(thread_percent, system_percent)` from `msacc:stats/2`. Standard
    /// build shape.
    Percent {
        /// Percent of the thread's accounted time spent in the
        /// state.
        thread: f64,
        /// Percent of the entire system's accounted time spent in
        /// the state on this thread.
        system: f64,
    },
    /// `(thread_percent, system_percent, state_transition_count)` from
    /// `msacc:stats/2` on an OTP build with `ERTS_MSACC_STATE_COUNTERS`
    /// defined. `msacc.erl:427-434` adds a `cnt` key to the stats counter
    /// map when the raw counter carried a `{Val, C}` tuple.
    PercentWithCount {
        /// Percent of the thread's accounted time spent in the state.
        thread: f64,
        /// Percent of the entire system's accounted time spent in
        /// the state on this thread.
        system: f64,
        /// State-transition count for the state.
        count: u64,
    },
}
