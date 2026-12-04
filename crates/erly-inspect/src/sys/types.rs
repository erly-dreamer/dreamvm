//! Typed reply shapes and flag enums for the `sys` function family.
//!
//! - [`SysStatus`] -- the decoded `{status, Pid, {module, Module}, [SItem]}`
//!   reply from `sys:get_status/1`.
//! - [`SysState`] -- the `running | suspended` discriminant from `SysStatus`.
//! - [`LogReply`] -- the two reply shapes from `sys:log/2`.
//! - [`StatisticsReply`] -- the three reply shapes from `sys:statistics/2`.
//! - [`Statistics`] -- the five-field stats struct inside `StatisticsReply::Stats`.
//! - [`LogFlag`] -- the closed set of flag atoms for `sys:log/2`.
//! - [`StatisticsFlag`] -- the closed set of flag atoms for `sys:statistics/2`.
//! - [`TraceFlag`] -- enables or disables `sys:trace/2,3`.
//! - [`SysTimeout`] -- finite milliseconds or `infinity`.
//!
//! These types live in their own module so the codec (encoding.rs) and decoder
//! (decoding.rs) can both import them without a circular dependency.

use std::num::NonZeroU32;

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// Whether `sys:trace/2,3` prints system events to `standard_io`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceFlag {
    /// Enable event tracing (`true`).
    On,
    /// Disable event tracing (`false`).
    Off,
}

/// A timeout accepted by timeout-bearing `sys` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysTimeout {
    /// Wait at most this many milliseconds.
    Millis(u64),
    /// Wait without a deadline.
    Infinity,
}

// ---------------------------------------------------------------------------
// DateTime
// ---------------------------------------------------------------------------

/// A decoded `calendar:datetime()` value from OTP.
///
/// OTP represents datetime as `{{Year, Month, Day}, {Hour, Minute, Second}}`
/// (per `calendar.erl` `datetime()`, `date()`, and `time()` type definitions),
/// a 2-tuple of two 3-tuples of non-negative integers. This struct captures
/// the typed, range-validated form.
///
/// Field ranges match the OTP calendar type constraints, with one
/// projection bound: the decoder narrows `year` to `u16` because the reply
/// it decodes carries a running-node wall-clock time from `sys:statistics`,
/// always far below the bound. The generic `calendar:datetime()` domain
/// (`year() :: integer()`) is wider than this struct represents.
/// - `year`: 0-65535
/// - `month`: 1-12
/// - `day`: 1-31
/// - `hour`: 0-23
/// - `minute`: 0-59
/// - `second`: 0-59
///
/// Decoding is done by [`crate::sys::decode_datetime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DateTime {
    /// Year. `u16` covers any year the `sys:statistics` wall-clock
    /// producer reports; the generic `calendar:datetime()` year domain is
    /// wider than this struct represents.
    pub year: u16,
    /// Month of the year: 1 (January) through 12 (December).
    pub month: u8,
    /// Day of the month: 1 through 31.
    pub day: u8,
    /// Hour of the day: 0 through 23.
    pub hour: u8,
    /// Minute of the hour: 0 through 59.
    pub minute: u8,
    /// Second of the minute: 0 through 59.
    pub second: u8,
}

// ---------------------------------------------------------------------------
// SysStatus
// ---------------------------------------------------------------------------

/// The decoded reply from `sys:get_status/1`.
///
/// OTP returns `{status, Pid, {module, Module}, [SItem]}` where `[SItem]`
/// is the fixed 5-element positional list `[PDict, SysState, Parent, Debug, Misc]`
/// constructed by `sys:get_status/5` (sys.erl lines 1005-1016).
///
/// `pdict`, `debug`, and `misc` are returned as opaque `Term` values; their
/// shapes vary across OTP behaviours and `format_status/2` overrides.
#[derive(Debug, Clone)]
pub struct SysStatus {
    /// The pid of the target process.
    pub pid: Pid,
    /// The behaviour module that implements the sys-message contract
    /// (`gen_server`, `gen_statem`, `gen_event`, `supervisor`, or a bare
    /// module that exports `system_continue/3` + `system_terminate/4`).
    /// This is not the user's callback module -- a `gen_server` started
    /// from `my_worker` reports `module = gen_server`, not `my_worker`.
    /// The callback module sits inside `Misc` after `format_status/2`
    /// runs, if the callback exports it. Source: `sys.erl:299`
    /// (`Status :: {status, Pid, {module, Module :: module()}, [SItem]}`,
    /// where `Module` is the second argument to
    /// `sys:handle_system_msg/6` -- the behaviour name).
    pub module: Atom,
    /// The process dictionary as a `[{Key, Value}]` list; opaque `Term`.
    pub pdict: Term,
    /// Whether the process is running or suspended.
    pub sys_state: SysState,
    /// The parent pid.
    pub parent: Pid,
    /// The debug options list `[dbg_opt()]`; opaque `Term`.
    pub debug: Term,
    /// Callback-module-specific miscellaneous info; opaque `Term`.
    pub misc: Term,
}

// ---------------------------------------------------------------------------
// SysState
// ---------------------------------------------------------------------------

/// The running / suspended state of an OTP-behaviour process.
///
/// Decoded from the `SysState` atom in the `get_status` items list.
/// Reference: `sys.erl` `get_status/5` (`SysState` is one of
/// `running | suspended`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysState {
    /// The process is accepting messages normally (`running` atom on the wire).
    Running,
    /// The process has been suspended via `sys:suspend/1` (`suspended` atom on
    /// the wire).
    Suspended,
}

// ---------------------------------------------------------------------------
// LogReply
// ---------------------------------------------------------------------------

/// The two reply shapes from `sys:log/2`.
///
/// Reference: `sys.erl` `debug_cmd({log, ...}, ...)` lines 1033-1042.
#[derive(Debug, Clone)]
pub enum LogReply {
    /// `ok` atom -- returned for the `true`, `{true, N}`, `false`, and
    /// `print` flags.
    Ok,
    /// `{ok, [system_event()]}` 2-tuple -- returned for the `get` flag.
    ///
    /// Events are returned as opaque `Term` values. OTP defines a
    /// 12-variant `system_event()` union plus a `term()` escape hatch
    /// (sys.erl lines 163-176); callers pattern-match on the shapes they
    /// care about.
    Events(Vec<Term>),
}

// ---------------------------------------------------------------------------
// StatisticsReply
// ---------------------------------------------------------------------------

/// The three reply shapes from `sys:statistics/2`.
///
/// Reference: `sys.erl` `statistics/2` spec lines 639-652.
#[derive(Debug, Clone)]
pub enum StatisticsReply {
    /// `ok` atom -- returned for the `true` and `false` flags.
    Ok,
    /// `{ok, no_statistics}` -- returned by `get` when stats are not enabled.
    NoStatistics,
    /// `{ok, [StatTuple]}` -- returned by `get` when stats are enabled.
    Stats(Box<Statistics>),
}

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

/// The five-field statistics struct from `sys:statistics/2` with `get`.
///
/// OTP guarantees all five keys (`start_time`, `current_time`, `reductions`,
/// `messages_in`, `messages_out`) are present in the proplist
/// (sys.erl `StatisticsTuple` type, lines 639-650).
///
/// `start_time` and `current_time` are `file:date_time()` =
/// `{{Year, Month, Day}, {Hour, Minute, Second}}` per
/// `calendar.erl`'s `datetime()` type, decoded as [`DateTime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statistics {
    /// When the statistics collection was enabled.
    pub start_time: DateTime,
    /// The current time at the moment of the `get` call.
    pub current_time: DateTime,
    /// Total reductions consumed since stats were enabled.
    pub reductions: u64,
    /// Total messages received since stats were enabled.
    pub messages_in: u64,
    /// Total messages sent since stats were enabled.
    pub messages_out: u64,
}

// ---------------------------------------------------------------------------
// LogFlag
// ---------------------------------------------------------------------------

/// The closed set of flag values for `sys:log/2`.
///
/// Reference: `sys.erl` `log/2` spec lines 570-577. Covers exactly the
/// OTP-defined flag values. If OTP adds a new flag value the enum gains a
/// variant deliberately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFlag {
    /// Enable logging with default buffer size (`true` atom on the wire).
    On,
    /// Enable logging with a custom buffer size N (`{true, N}` tuple on the
    /// wire). `N` must be a positive integer per the OTP spec
    /// (`pos_integer()`); `NonZeroU32` rules out 0 at the type level.
    OnLast(NonZeroU32),
    /// Disable logging (`false` atom on the wire).
    Off,
    /// Fetch the current log of recorded events (`get` atom on the wire).
    Get,
    /// Print recorded events to standard_io on the target node
    /// (`print` atom on the wire).
    Print,
}

// ---------------------------------------------------------------------------
// StatisticsFlag
// ---------------------------------------------------------------------------

/// The closed set of flag values for `sys:statistics/2`.
///
/// Reference: `sys.erl` `statistics/2` spec lines 639-652. Covers exactly
/// the OTP-defined flag values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsFlag {
    /// Enable statistics collection (`true` atom on the wire).
    On,
    /// Disable statistics collection (`false` atom on the wire).
    Off,
    /// Fetch the current statistics (`get` atom on the wire).
    Get,
}
