//! Public value types: [`MsaccData`], [`MsaccThread`],
//! [`MsaccKind`], [`MsaccThreadType`], [`MsaccState`],
//! [`MsaccCounter`].

/// A parsed msacc result.
///
/// One [`MsaccThread`] entry per row of the source term.
/// `msacc:stats/0` produces per-thread rows; `stats(type, _)` merges
/// rows into type groups; the `realtime` and `runtime` selectors keep
/// the row granularity of the data they receive, so they can yield
/// either form. Order follows the source term (which is the order the
/// producing `msacc:stats` call returned; those wrappers sort their
/// rows before returning).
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
    /// harnesses. For parsed data, prefer [`crate::msacc::parse_bytes`] /
    /// [`crate::msacc::parse_term`].
    pub fn new(kind: MsaccKind, threads: Vec<MsaccThread>) -> Self {
        Self { kind, threads }
    }
}

/// Which msacc form produced the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccKind {
    /// `msacc:stats/0` form (the `'$type' => msacc_data` marker).
    /// Counter values are microseconds: `msacc:stats/0` converts the
    /// runtime's native perf counters with
    /// `erlang:convert_time_unit(_, perf_counter, 1000000)`.
    Data,
    /// `msacc:stats/2` form (the `'$type' => msacc_stats` marker),
    /// produced by the `realtime` and `runtime` selectors. Counter
    /// values are percentages, with a per-row `system` field.
    Stats,
}

/// One thread or type-group accounting entry.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MsaccThread {
    /// Thread category (scheduler, async, ...).
    pub thread_type: MsaccThreadType,
    /// Thread / scheduler identifier. `None` for type-merged entries
    /// produced by `msacc:stats(type, Data)` (including `realtime`/`runtime`
    /// applied to already type-merged input), which aggregates threads
    /// by type and strips the `id` key; `Some(n)` for per-thread entries.
    pub id: Option<u32>,
    /// Per-row system percentage. `Some` only when
    /// [`MsaccData::kind`] is [`MsaccKind::Stats`].
    pub system_percent: Option<f64>,
    /// Per-state counter cells. Order follows the source map's pair
    /// order (OTP leaves map iteration order unspecified; callers
    /// that want lex order sort themselves).
    pub counters: Vec<(MsaccState, MsaccCounter)>,
}

/// Thread category, per `msacc:msacc_type/0`.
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

/// Microstate, per `msacc:msacc_state/0`.
///
/// Closed enum pinned to the OTP 28 fifteen-state catalogue. An
/// unknown wire atom returns `MsaccError::InvalidShape` rather than
/// being silently wrapped in an `Unknown` variant.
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
    /// Wire atom is `"gc_full"`, not the `gc_fullsweep` name the
    /// Erlang type spec documents; the C source is authoritative for
    /// wire data.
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
/// `ERTS_MSACC_STATE_COUNTERS` defined. Standard OTP builds emit
/// `Microseconds` (Data form) and `Percent` (Stats form); the
/// `WithCount` variants carry an additional state-transition count
/// and are decoded when present.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MsaccCounter {
    /// Microseconds-since-reset for the state, as normalized by
    /// `msacc:stats/0` from the runtime's native perf counters.
    /// Standard build shape.
    Microseconds(u64),
    /// Microseconds plus a state-transition count, from an OTP build
    /// with `ERTS_MSACC_STATE_COUNTERS` defined. The ERTS C layer emits
    /// a `{PerfCount, StateCount}` 2-tuple; `msacc:stats/0` converts
    /// `PerfCount` to microseconds before wrapping.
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
    /// defined. The stats counter map carries an extra `cnt` key when
    /// the raw counter was a `{Val, C}` tuple.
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
