//! Typed shapes for `process_info/1,2` reply values.
//!
//! All types are `Clone + Debug`. `ProcessInfo` derives `Default` so the
//! decoder can construct one incrementally as it walks the proplist.

use erly_etf::Term;
use erly_symbols::{Atom, Pid, Port};

// ---------------------------------------------------------------------------
// ProcessStatus
// ---------------------------------------------------------------------------

/// The current scheduler status of a process.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_info/2` spec for key
/// `status`. The six atoms are the complete set as of OTP 28.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Process is in the exit phase.
    Exiting,
    /// Process is currently garbage-collecting.
    GarbageCollecting,
    /// Process is waiting for a message or signal.
    Waiting,
    /// Process is currently running on a scheduler.
    Running,
    /// Process is runnable but not yet scheduled.
    Runnable,
    /// Process is suspended.
    Suspended,
}

// ---------------------------------------------------------------------------
// ProcessPriority
// ---------------------------------------------------------------------------

/// The scheduling priority of a process.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_info/2` spec for key
/// `priority`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPriority {
    /// Low priority.
    Low,
    /// Normal priority (the default).
    Normal,
    /// High priority.
    High,
    /// Maximum priority (reserved for the runtime itself).
    Max,
}

// ---------------------------------------------------------------------------
// MessageQueueData
// ---------------------------------------------------------------------------

/// Mailbox storage strategy.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_info/2` spec for key
/// `message_queue_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageQueueData {
    /// Messages stored off the process heap.
    OffHeap,
    /// Messages stored on the process heap.
    OnHeap,
}

// ---------------------------------------------------------------------------
// Mfa
// ---------------------------------------------------------------------------

/// A `{Module, Function, Arity}` triple. Re-exported from
/// `erly-symbols`. `arity` is `u32`; OTP's enforced bound is 0..=255,
/// but the wire decoder accepts any value that fits in `u32` and stores
/// it as-is. A non-OTP peer or corrupt data producing an out-of-range
/// arity is not rejected at this layer.
///
/// Used by `current_function`, `initial_call`, `last_calls` frames, and
/// `current_stacktrace` MFA portions.
pub use erly_symbols::Mfa;

// ---------------------------------------------------------------------------
// MfaLocation
// ---------------------------------------------------------------------------

/// An MFA triple with an optional source location.
///
/// Used by `current_location` and `current_stacktrace` frames, which carry
/// `[{file, F}, {line, L}]` info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MfaLocation {
    /// The MFA.
    pub mfa: Mfa,
    /// Source file path, if available.
    pub file: Option<String>,
    /// Source line number, if available.
    pub line: Option<u64>,
}

// ---------------------------------------------------------------------------
// StackFrameArity / StackFrame
// ---------------------------------------------------------------------------

/// Arity slot of a stack-trace frame.
///
/// Per `erts/preloaded/src/erlang.erl::stack_item/0` (lines 8440-8445), the
/// third element of a `current_stacktrace` frame is `arity() | (Args :: [term()])`.
/// Frames captured from `try ... catch` or argument-preserving raises carry
/// the arglist; frames from ordinary call traces carry the integer arity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackFrameArity {
    /// Integer arity (the common case).
    Arity(u8),
    /// Argument list (preserved when the frame captured arguments).
    Args(Vec<Term>),
}

/// A `current_stacktrace` frame: MFA-or-args plus optional source location.
///
/// Distinct from [`MfaLocation`] (used by `current_location`) because the
/// stack-frame third element may be an arglist rather than an integer arity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Integer arity or captured argument list.
    pub arity: StackFrameArity,
    /// Source file path, if available.
    pub file: Option<String>,
    /// Source line number, if available.
    pub line: Option<u64>,
}

// ---------------------------------------------------------------------------
// LinkTarget
// ---------------------------------------------------------------------------

/// A target in a process's link set.
///
/// `links` returns a list of pids and ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A linked process.
    Pid(Pid),
    /// A linked port.
    Port(Port),
}

// ---------------------------------------------------------------------------
// MonitorTarget
// ---------------------------------------------------------------------------

/// A monitoring target from the `monitors` process-info key.
///
/// The wire shape is `{process, Pid | {Name, Node}}`,
/// `{port, Port | {Name, Node}}`, or `{time_offset, Atom}`.
///
/// Note: the OTP type spec at `erlang.erl:8420-8422` lists only
/// `process | port` as monitor tag atoms. That spec is incomplete
/// relative to the implementation: `erl_bif_info.c:1830-1838`
/// also emits `time_offset` for `ERTS_MON_TYPE_TIME_OFFSET` monitors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorTarget {
    /// Monitoring a process by direct pid.
    Process(Pid),
    /// Monitoring a process by registered name on a node.
    ProcessName {
        /// Registered name.
        name: Atom,
        /// Node name atom.
        node: Atom,
    },
    /// Monitoring a port by direct port reference.
    Port(Port),
    /// Monitoring a port by registered name on a node.
    ///
    /// Per `erts/preloaded/src/erlang.erl:8420-8422`, monitor targets share
    /// the union `pid() | port() | {RegName, Node}`; the registered-name form
    /// applies to both `process` and `port` tags.
    PortName {
        /// Registered name.
        name: Atom,
        /// Node name atom.
        node: Atom,
    },
    /// Monitoring the system clock offset via
    /// `erlang:monitor(time_offset, clock_service)`.
    ///
    /// Wire shape: `{time_offset, Atom}` where the atom is `clock_service` in
    /// current OTP (`erl_bif_info.c:1830-1838`, `ERTS_MON_TYPE_TIME_OFFSET`).
    /// The atom payload is captured as-is rather than matched literally, so a
    /// future OTP-introduced sub-type surfaces unchanged.
    TimeOffset(Atom),
}

// ---------------------------------------------------------------------------
// MonitorBy
// ---------------------------------------------------------------------------

/// An entry in the `monitored_by` list.
///
/// Who is monitoring this process. May be a pid, a port, or a NIF resource
/// reference (surfaces as `Other(Term)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorBy {
    /// A process monitors this one.
    Pid(Pid),
    /// A port monitors this one.
    Port(Port),
    /// A NIF resource or other entity monitors this one (raw term preserved).
    Other(Term),
}

// ---------------------------------------------------------------------------
// GarbageCollection
// ---------------------------------------------------------------------------

/// Decoded `garbage_collection` proplist.
///
/// The well-known keys are typed; any additional keys returned by the BIF
/// (version-specific additions) are preserved verbatim in `extra`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GarbageCollection {
    /// `minor_gcs`: number of minor GCs since process creation.
    pub minor_gcs: Option<u64>,
    /// `fullsweep_after`: threshold for triggering full sweeps.
    pub fullsweep_after: Option<u64>,
    /// `min_heap_size`: minimum heap size in words.
    pub min_heap_size: Option<u64>,
    /// `min_bin_vheap_size`: minimum binary virtual heap size in words.
    pub min_bin_vheap_size: Option<u64>,
    /// `max_heap_size`: map form (size/kill/error_logger/include_shared_binaries).
    /// Stored as raw Term because the map shape is typed separately when
    /// queried directly via `Item::MaxHeapSize`.
    pub max_heap_size: Option<Term>,
    /// Keys not in the well-known set, preserved verbatim.
    pub extra: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// MaxHeapSize
// ---------------------------------------------------------------------------

/// Typed form of the `max_heap_size` Erlang map.
///
/// The BIF returns `#{size => N, kill => bool, error_logger => bool,
/// include_shared_binaries => bool}` (OTP 21+).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxHeapSize {
    /// Maximum heap size in words (0 = disabled).
    pub size: u64,
    /// Whether the VM kills the process when the limit is exceeded.
    pub kill: bool,
    /// Whether an error report is generated when the limit is exceeded.
    pub error_logger: bool,
    /// Whether the limit includes shared binary heap.
    pub include_shared_binaries: bool,
}

// ---------------------------------------------------------------------------
// BinaryRef
// ---------------------------------------------------------------------------

/// A reference-counted binary entry from the `binary` process-info key.
///
/// Each entry is `{Id, Size, RefCount}`; all three are non-negative integers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryRef {
    /// Internal binary identifier.
    pub id: u64,
    /// Binary size in bytes.
    pub size: u64,
    /// Reference count.
    pub ref_count: u64,
}

// ---------------------------------------------------------------------------
// LastCalls / LastCall
// ---------------------------------------------------------------------------

/// A single entry in the `last_calls` list.
///
/// OTP's `process_info(Pid, last_calls)` emits bare atoms `send`,
/// `receive`, and `timeout` for the built-in pseudo-operations, and
/// `{M, F, A}` tuples for ordinary function calls. The `mfa()` spec in
/// `erlang.erl` is therefore incomplete; bare atoms are real wire shapes.
/// See `erl_bif_info.c` lines 2216-2221.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastCall {
    /// An ordinary function call recorded as `{M, F, A}`.
    Mfa(Mfa),
    /// The built-in `send` pseudo-operation (atom `send` on the wire).
    Send,
    /// The built-in `receive` pseudo-operation (atom `receive` on the wire).
    Receive,
    /// The built-in `timeout` pseudo-operation (atom `timeout` on the wire).
    Timeout,
}

/// Result of the `last_calls` process-info key.
///
/// Returns `false` when call saving is disabled for the process, or a list
/// of recent [`LastCall`] entries when enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastCalls {
    /// Call saving is disabled (`last_calls` returned the atom `false`).
    Disabled,
    /// Call saving is enabled; the list of recently executed calls.
    Enabled(Vec<LastCall>),
}

// ---------------------------------------------------------------------------
// Suspending
// ---------------------------------------------------------------------------

/// An entry in the `suspending` process-info list.
///
/// Each entry is `{Pid, ActiveCount, OutstandingCount}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suspending {
    /// The process that this process is trying to suspend.
    pub pid: Pid,
    /// Number of active suspend requests.
    pub active: u64,
    /// Number of outstanding suspend requests.
    pub outstanding: u64,
}

// ---------------------------------------------------------------------------
// DictionaryEntry
// ---------------------------------------------------------------------------

/// A single entry from a `{dictionary, Key}` per-key query result.
///
/// Multiple `Item::DictionaryKey(K)` items in one `info_items` call each
/// append one entry to `ProcessInfo::dictionary_keys`.
#[derive(Debug, Clone, PartialEq)]
pub struct DictionaryEntry {
    /// The dictionary key as decoded from the reply (the term the node
    /// echoed back), validated as the same structural ETF term as the
    /// requested key ([`erly_etf::terms_identical`], following OTP's
    /// `eq`: exact numbers, fun-table closure identity, bit contents;
    /// maps match as unordered sets of identical `(key, value)` pairs).
    /// Wire spellings may still differ from the request's (e.g. a `[]`
    /// request echoes as [`Term::Nil`], and a fun echoes with the fun
    /// table's canonical legacy fields), and a request whose map key
    /// stores its pairs in a different order still validates against
    /// the echo.
    pub key: Term,
    /// The associated value, or `None` if the key was not present in the
    /// process dictionary.
    pub value: Option<Term>,
}

// ---------------------------------------------------------------------------
// ProcessInfo
// ---------------------------------------------------------------------------

/// Typed output of `erlang:process_info/1,2`.
///
/// Most fields are `Option<T>`. A field is `Some(v)` only when the
/// corresponding [`Item`] was queried and the BIF returned a value for
/// it. A field is `None` when the item was not requested, or when OTP
/// returned a recognized wrapped unavailability value for it -- e.g.
/// `{current_function, undefined}`, `{current_location, undefined}`, or
/// `{registered_name, []}`.
///
/// A bare `undefined` atom inside the proplist is not a per-item
/// marker: OTP always wraps per-item results in a two-tuple
/// (`erl_bif_info.c` `process_info_aux`), so a malformed bare
/// `undefined` element is rejected as
/// [`crate::process_info::ProcessInfoError::UnexpectedReply`]. Only a
/// top-level `undefined`
/// reply means the process is dead, surfacing as `Ok(None)`.
///
/// Exception: `parent` and `label` use `Option<Option<T>>` because the BIF
/// wraps their `undefined` return in the normal `{key, undefined}` tuple
/// shape (the value is `undefined`, not the proplist element). `Some(None)`
/// means "queried and BIF returned `undefined`"; `None` means "not queried".
///
/// `dictionary_keys` is a flat `Vec<DictionaryEntry>` accumulating results
/// from multiple `Item::DictionaryKey(K)` items in one `info_items` call.
///
/// [`Item`]: crate::process_info::Item
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessInfo {
    /// `registered_name`: the atom the process is registered under.
    /// `None` when not registered or not queried.
    pub registered_name: Option<Atom>,
    /// `current_function`: the `{M, F, A}` triple currently executing.
    /// `None` when not queried or the BIF returned `undefined` (process
    /// has not entered any function yet).
    pub current_function: Option<Mfa>,
    /// `initial_call`: the `{M, F, A}` the process was spawned with.
    pub initial_call: Option<Mfa>,
    /// `status`: scheduler status.
    pub status: Option<ProcessStatus>,
    /// `messages`: mailbox snapshot (potentially expensive).
    pub messages: Option<Vec<Term>>,
    /// `message_queue_len`: number of messages in the mailbox.
    pub message_queue_len: Option<u64>,
    /// `links`: pids and ports linked to this process.
    pub links: Option<Vec<LinkTarget>>,
    /// `monitors`: targets this process is monitoring.
    pub monitors: Option<Vec<MonitorTarget>>,
    /// `monitored_by`: pids/ports/resources monitoring this process.
    pub monitored_by: Option<Vec<MonitorBy>>,
    /// `dictionary`: full process dictionary snapshot (potentially expensive).
    pub dictionary: Option<Vec<(Term, Term)>>,
    /// Per-key dictionary query results from `Item::DictionaryKey(K)`.
    pub dictionary_keys: Vec<DictionaryEntry>,
    /// `trap_exit`: whether the process traps exit signals.
    pub trap_exit: Option<bool>,
    /// `error_handler`: the module registered as the error handler.
    pub error_handler: Option<Atom>,
    /// `heap_size`: process heap size in words.
    pub heap_size: Option<u64>,
    /// `stack_size`: stack size in words.
    pub stack_size: Option<u64>,
    /// `memory`: total memory consumption in bytes.
    pub memory: Option<u64>,
    /// `garbage_collection`: GC configuration proplist.
    pub garbage_collection: Option<GarbageCollection>,
    /// `group_leader`: the group leader pid.
    pub group_leader: Option<Pid>,
    /// `reductions`: reduction count.
    pub reductions: Option<u64>,
    /// `priority`: scheduling priority.
    pub priority: Option<ProcessPriority>,
    /// `trace`: trace flag bitmask (internal). Non-negative integer per
    /// `erts/preloaded/src/erlang.erl:8437`.
    pub trace: Option<u64>,
    /// `binary`: reference-counted binaries held by this process.
    pub binary: Option<Vec<BinaryRef>>,
    /// `sequential_trace_token`: the sequential trace token, or `[]` if none.
    pub sequential_trace_token: Option<Term>,
    /// `catchlevel`: the current catch level (internal).
    pub catchlevel: Option<u32>,
    /// `backtrace`: the raw backtrace binary (potentially expensive).
    pub backtrace: Option<Vec<u8>>,
    /// `last_calls`: `Some(LastCalls::Disabled)` when call saving
    /// is off for this process (the `false` atom on the wire),
    /// `Some(LastCalls::Enabled(_))` when saving is on (a list of
    /// recent [`LastCall`] entries, possibly empty), and `None` when
    /// the key was not requested in this call.
    pub last_calls: Option<LastCalls>,
    /// `total_heap_size`: total heap size in words (includes off-heap).
    pub total_heap_size: Option<u64>,
    /// `suspending`: processes this process is trying to suspend.
    pub suspending: Option<Vec<Suspending>>,
    /// `min_heap_size`: minimum heap size in words.
    pub min_heap_size: Option<u64>,
    /// `min_bin_vheap_size`: minimum binary virtual heap size in words.
    pub min_bin_vheap_size: Option<u64>,
    /// `max_heap_size`: maximum heap size configuration map.
    pub max_heap_size: Option<MaxHeapSize>,
    /// `current_location`: `{M, F, A}` with source location info.
    pub current_location: Option<MfaLocation>,
    /// `current_stacktrace`: stack frames; per-frame third element may be
    /// integer arity or argument list (see [`StackFrameArity`]).
    pub current_stacktrace: Option<Vec<StackFrame>>,
    /// `message_queue_data`: mailbox storage strategy.
    pub message_queue_data: Option<MessageQueueData>,
    /// `garbage_collection_info`: raw GC info proplist (opaque `Term`).
    pub garbage_collection_info: Option<Term>,
    /// `magic_ref`: list of magic-ref binary terms (opaque `Term`s).
    pub magic_ref: Option<Vec<Term>>,
    /// `fullsweep_after`: GC fullsweep threshold (also in `garbage_collection`).
    pub fullsweep_after: Option<u32>,
    /// `parent`: the process that spawned this one.
    /// `Some(Some(pid))` = queried and parent is `pid`.
    /// `Some(None)` = queried and BIF returned `undefined` (e.g. `init`).
    /// `None` = not queried.
    pub parent: Option<Option<Pid>>,
    /// `async_dist`: whether async distribution is enabled (OTP 25.3+).
    pub async_dist: Option<bool>,
    /// `label`: process label term (OTP 27.2+).
    /// `Some(Some(term))` = queried and label is `term`.
    /// `Some(None)` = queried and BIF returned `undefined` (unlabeled).
    /// `None` = not queried.
    pub label: Option<Option<Term>>,
    /// `priority_messages`: whether priority messages are enabled (OTP 28+).
    pub priority_messages: Option<bool>,
}
