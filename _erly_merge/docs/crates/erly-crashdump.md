# erly-crashdump

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols`)

## What this crate is

A reader for the OTP `erl_crash.dump` text format, the file the
BEAM emulator emits when it terminates abnormally. Input is the
raw bytes of a crash dump (typically a few-MB to a few-GB UTF-8
text file). Output is a typed `CrashDump` value with header
metadata, an index of every tagged section, and typed
projections of the high-value summary sections (atoms, loaded
modules, process table, port table, ETS table, distribution,
memory). The crate decides nothing about whether a dump
indicates a *bug*, a *capacity problem*, or a *misconfiguration*;
it surfaces the *shape* of the dump, normalised once so
callers do not redo the per-section sifting work.

This is the second crate of phase 7.5 (focused-toolbox
follow-on) and the first format-reader crate added since phase 6.
The forcing function is the toolbox-grade test: anyone writing
crash-triage tooling, post-mortem dashboards, or CI failure-log
grepping over OTP nodes reaches for a typed crashdump reader as
their first hour of work. The OTP `crashdump_viewer` is
GUI-focused and has no programmatic-extract API; line-grepping
crash dumps by hand is the current alternative. This crate
replaces the line-grep with a typed value.

Reference: `~/github/erlang/otp/erts/doc/guides/crash_dump.md`
(canonical documentation of the format -- regenerable via
`mise current`),
`~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl`
(OTP's reference parser; load-bearing for the section-tag set
and the per-section line-format), and
`~/github/erlang/otp/lib/observer/test/crashdump_viewer_SUITE_data/`
(real-world crash dump fixtures shipped in the OTP test suite).
Where the doc and the source disagree, the source wins.

For ADR 0008 purposes this crate is classified as a
format-reader crate, so the differential-oracle discipline
applies: `from_bytes` is the surface the oracle exercises. The
oracle compares our parsed output against fields extracted from
`crashdump_viewer:start_link/1` for a corpus of real crash dumps
generated with `mise.toml`-pinned OTP. That reader classification
is about *what owes an oracle*, not a claim that the crate only
reads: it also ships the `CrashDumpBuilder` producer-side door,
which lets a live VM assemble the typed value model in memory.
Round-trip is *not* a property of this crate alone, because
text-format *rendering* is out of domain (it lives in
`erly-crashdump-encode`); the builder produces the value model
that encoder consumes.

## Scope

A single crate exposing a typed `CrashDump` value, an entry
point `from_bytes` that accepts raw crash dump bytes, typed
projections of the seven summary sections listed below, an
index of all other sections (with raw bodies for caller
post-processing), and a typed `CrashDumpError` for malformed
input.

### Public API

```text
/// Cheap format probe per ADR 0018. Returns `true` when `bytes`
/// starts with the mandatory `=erl_crash_dump:` sentinel. Never
/// allocates; inspects only the first 16 bytes.
pub fn probe(bytes: &[u8]) -> bool;

pub fn from_bytes(bytes: &[u8]) -> Result<CrashDump<'_>, CrashDumpError>;

/// Producer-side builder: assemble a `CrashDump` from structured VM
/// state (no source bytes to parse) so `erly-crashdump-encode` can
/// serialise it. `from_bytes` is the reader; this is the writer's door.
/// Fills the parse-only bookkeeping (section index, atom hints, parse
/// warnings, lazy term sections) with empty defaults. Used by a live
/// BEAM-compatible VM emitting its own `erl_crash.dump`.
pub fn CrashDump::builder(header: CrashDumpHeader) -> CrashDumpBuilder<'_>;
// CrashDumpBuilder setters (chainable, each takes producer-held data):
//   .atoms(Vec<Atom>) .loaded_modules(LoadedModulesSummary)
//   .processes(Vec<ProcessEntry>) .ports(Vec<PortEntry>)
//   .ets_tables(Vec<EtsTableEntry>) .distribution(DistributionSummary)
//   .memory(MemoryInfo) .schedulers(Vec<SchedulerInfo>)
//   .local_node(Atom) .truncated(bool) .build() -> CrashDump

/// Building blocks for the cross-process heap resolver (Open Q5).
/// Parse a single inline term from crashdump heap text.
/// Returns the parsed `TermValue` and the remaining unparsed input,
/// or `None` if the input does not begin with a recognisable term.
/// Reference: `erl_process_dump.c` encoding rules.
pub fn parse_inline_term(input: &str) -> Option<(TermValue, &str)>;

/// Parse a single heap entry (`addr: term`) from crashdump heap text.
/// Returns `(address, HeapEntry)` on success or `None` on parse failure.
/// Used by the heap-resolver sibling crate (Open Q5) to walk process heaps.
pub fn parse_heap_entry(input: &str) -> Option<(u64, HeapEntry)>;
```

Crash dumps are UTF-8 text. Bytes that are not valid UTF-8
surface as `CrashDumpError::InvalidUtf8 { offset }`; the
emulator emits ASCII (with non-printable bytes encoded as hex
or base64 in the `=binary:` section bodies). The `=binary:`
section's payload is base64-decoded into `BinaryData::data` so
callers see the original bytes; the `=literals` section is
parsed into a `LiteralArea` of typed heap entries.

The parser accepts crash dump format versions up to `0.5`, the
current OTP-emitted version and the maximum accepted by
`crashdump_viewer`. Newer versions return
`CrashDumpError::UnsupportedVersion` so future grammar drift is
not silently accepted.

The returned `CrashDump<'a>` borrows from `bytes` to keep the
allocation profile flat; callers wanting an owned value
clone individual fields. This matches the `erly_beam_format::
ParsedBeam<'a>` shape.

The crate root re-exports `erly_symbols::{Atom, NodeName, Pid, Port, Ref}`:
process and scheduler entries hold `Pid`s, port entries `Port`s, the
distribution summary `NodeName`s, and every module / function name is
an `Atom`. A caller reading the parsed dump needs no direct
`erly-symbols` dependency to spell them.

### Output shape

```text
pub struct CrashDump<'a> {
    pub header: CrashDumpHeader,
    pub atoms: AtomTable,
    pub loaded_modules: LoadedModulesSummary,
    pub processes: ProcessSummary<'a>,
    pub ports: PortSummary<'a>,
    pub ets_tables: EtsTableSummary<'a>,
    pub distribution: DistributionSummary,
    pub memory: MemoryInfo,
    pub schedulers: Vec<SchedulerInfo>,
    pub dirty_schedulers: Vec<DirtySchedulerInfo>,
    pub dirty_cpu_run_queue: Option<DirtyRunQueue>,
    pub dirty_io_run_queue: Option<DirtyRunQueue>,
    pub allocators: Vec<AllocatorInfo>,
    pub timers: Vec<TimerEntry>,
    pub stacks: Vec<ProcessStack>,
    pub funs: Vec<FunEntry>,
    // Term-decoded sections: empty after `from_bytes` (lazy by
    // default). Populate per-section via methods or all at once via
    // `load_all_terms`.
    pub proc_heaps: Vec<ProcessHeap>,
    pub proc_messages_list: Vec<ProcessMessages>,
    pub proc_dictionaries: Vec<ProcessDictionary>,
    pub persistent_terms: Vec<PersistentTermEntry>,
    pub literals: Option<LiteralArea>,
    pub binaries: Vec<BinaryData>,
    pub sections: SectionIndex<'a>,
}

impl<'a> CrashDump<'a> {
    pub fn is_truncated(&self) -> bool;
    pub fn local_node(&self) -> &erly_symbols::Atom;

    /// Non-fatal degradations recorded while parsing typed section
    /// bodies. Per-line malformed values inside `=memory`, `=atoms`,
    /// `=mod:Name`, `=visible_node` / `=hidden_node` / `=not_connected`,
    /// `=proc:Pid`, and `=port:Id` sections skip-and-continue rather than
    /// rejecting the dump; each skipped line is recorded here. Lazy term
    /// decoders (`=proc_heap`, `=proc_messages`, `=proc_dictionary`) also
    /// record warnings for unparseable lines -- see `parse_proc_heap` etc.
    /// Empty for a clean dump.
    pub fn parse_warnings(&self) -> &[ParseWarning];

    /// Lazy term-section access. Each `parse_*` decodes one section
    /// on demand and returns the decoded value plus any parse warnings
    /// for that section. Each `iter_*` streams every matching section
    /// via callback with `(T, Vec<ParseWarning>)`. `load_all_terms`
    /// populates every term-section field and accumulates warnings into
    /// `CrashDump::parse_warnings`.
    pub fn link_monitors(&self, pid_str: &str) -> Option<Vec<LinkMonitor>>;
    pub fn stack_registers(&self, pid_str: &str) -> Option<StackRegisters>;
    pub fn parse_proc_heap(&self, pid_str: &str) -> Option<(ProcessHeap, Vec<ParseWarning>)>;
    pub fn iter_proc_heaps<F: FnMut(ProcessHeap, Vec<ParseWarning>)>(&self, f: F);
    pub fn parse_proc_messages(&self, pid_str: &str) -> Option<(ProcessMessages, Vec<ParseWarning>)>;
    pub fn iter_proc_messages<F: FnMut(ProcessMessages, Vec<ParseWarning>)>(&self, f: F);
    pub fn parse_proc_dictionary(&self, pid_str: &str) -> Option<(ProcessDictionary, Vec<ParseWarning>)>;
    pub fn iter_proc_dictionaries<F: FnMut(ProcessDictionary, Vec<ParseWarning>)>(&self, f: F);
    pub fn parse_persistent_terms(&self) -> (Vec<PersistentTermEntry>, Vec<ParseWarning>);
    pub fn parse_literals(&self) -> Option<(LiteralArea, Vec<ParseWarning>)>;
    pub fn parse_binary(&self, addr_str: &str) -> Option<(Option<BinaryData>, Vec<ParseWarning>)>;
    pub fn iter_binaries<F: FnMut(Option<BinaryData>, Vec<ParseWarning>)>(&self, f: F);
    pub fn load_all_terms(&mut self);

    /// O(1) tag lookup using the secondary index built during
    /// `from_bytes`. Returns sections with the given tag in source
    /// order. Empty slice when no sections carry the tag.
    ///
    /// Contrast with `sections.iter_sections(tag)` which is O(n)
    /// per call but does not require the secondary index (e.g.
    /// after serde deserialisation). Both surfaces are preserved:
    /// the iterator form is fine for one-off scans.
    pub fn sections_by_tag(&self, tag: &str) -> &[SectionRef<'_>];

    /// Atom-search skip. Returns sections whose bloom filter says the
    /// named atom may be present. False positives possible; false
    /// negatives are not.
    pub fn sections_containing_atom(
        &self,
        name: &str,
    ) -> impl Iterator<Item = &SectionRef<'a>>;
}

pub struct CrashDumpHeader {
    /// Crash dump format version from the `=erl_crash_dump:<version>`
    /// section tag. Versions newer than 0.5 are rejected, matching
    /// `crashdump_viewer`'s maximum-version check.
    pub dump_version: String,
    /// Creation time, as the literal string the emulator wrote
    /// (e.g. "Thu Sep 25 14:23:11 2025"). Format varies across
    /// OTP versions; the parser carries it verbatim.
    pub created: String,
    /// Slogan: the reason for the crash. Verbatim from the
    /// emulator; may be operator-controlled (via
    /// `erlang:halt/1`) or system-generated.
    pub slogan: String,
    /// System version string, e.g. "Erlang/OTP 28 [erts-15.0]".
    pub system_version: String,
    /// Atom count at crash time.
    pub atom_count: u32,
    /// Thread that triggered the dump, verbatim from the
    /// emulator's `Calling Thread:` line (e.g. `"scheduler:1"`,
    /// a named auxiliary thread like `"async_1"`, or a raw
    /// thread pointer for unnamed threads). Source:
    /// `erts/emulator/beam/break.c::erl_crash_dump_v`.
    pub triggering_thread: String,
    /// Verbatim contents of the `Taints:` line (NIFs and drivers
    /// that have loaded native code). `None` when the line is
    /// absent (older OTP, or a node that loaded no NIFs and no
    /// native drivers); `Some("")` when the line is present but
    /// empty. Operationally useful: a crash in a tainted node
    /// points triage at the named NIF / driver as a suspect.
    pub taints: Option<String>,
}

pub struct AtomTable {
    /// Atoms in the order they were emitted by the emulator
    /// (which is the order of the atom-table indices, not the
    /// order of declaration). OTP's source-level quote delimiters
    /// are removed, and the escape grammar emitted by
    /// `erl_printf_term.c::print_atom_name` is decoded before atom
    /// construction: escaped quotes and backslashes, named control
    /// escapes, three-digit octal escapes, and literal UTF-8.
    pub atoms: Vec<erly_symbols::Atom>,
}

pub struct LoadedModulesSummary {
    /// One entry per loaded module. Both `current` and `old`
    /// version sizes are present when the module has both;
    /// only `current` when it is the lone version.
    pub modules: Vec<LoadedModuleEntry>,
    /// Total bytes attributed to loaded code, as reported by
    /// the emulator's `Current code:` summary line. Distinct
    /// from the sum of per-module sizes (which may differ due
    /// to alignment).
    pub total_bytes: u64,
    /// Total bytes attributed to retained old code from the
    /// emulator's `Old code:` summary line.
    pub old_total_bytes: Option<u64>,
}

pub struct LoadedModuleEntry {
    pub module: erly_symbols::Atom,
    pub current_code_size: u64,
    pub old_code_size: Option<u64>,
}

pub struct ProcessSummary<'a> {
    /// One entry per `=proc:Pid` section. Internal sections
    /// (`=proc_heap`, `=proc_stack`, etc.) for each process
    /// remain in the section index for caller post-processing.
    pub processes: Vec<ProcessEntry<'a>>,
}

/// OTP encodes links and monitors in the same `Link list` field.
/// `{to,<pid>,#Ref<...>}` becomes `MonitorTarget::Pid`; the nested-tuple
/// form `{to,{Name,Node},#Ref<...>}` (emitted when `ERTS_ML_FLG_NAME` is
/// set, defined in `erl_monitor_link.h:503`) becomes `MonitorTarget::Name`.
/// `{from,...}` entries are the inverse direction and are not captured here.
///
/// Defined once in `erly-symbols` per ADR 0004; re-exported here for
/// callers of this crate.
pub use erly_symbols::MonitorTarget;
// variants: Pid(erly_symbols::Pid), Name(erly_symbols::Atom)

pub struct ProcessEntry<'a> {
    pub pid: erly_symbols::Pid,
    pub registered_name: Option<erly_symbols::Atom>,
    pub state: ProcessState,
    pub spawned_as: Option<MfaArgs<'a>>,
    /// Current function when OTP emits `Last scheduled in for:`.
    pub last_scheduled_in_for: Option<MfaArgs<'a>>,
    /// Current function when OTP emits `Current call:`.
    pub current_call: Option<MfaArgs<'a>>,
    pub message_queue_length: Option<u32>,
    /// Number of heap fragments from `Number of heap fragments:`.
    pub heap_fragment_count: Option<u64>,
    /// Total heap-fragment data words from `Heap fragment data:`.
    pub heap_fragment_data: Option<u64>,
    /// Saved calls from `Last calls:`, in the order OTP emitted them.
    pub last_calls: Vec<SavedCall<'a>>,
    /// Total heap words (stack + heap combined; OTP emits `Stack+heap`).
    pub heap_total_words: Option<u64>,
    pub old_heap_words: Option<u64>,
    /// Pids this process is linked to.
    pub links: Vec<erly_symbols::Pid>,
    /// Targets this process monitors, extracted from the `Link list` field.
    pub monitors: Vec<MonitorTarget>,
    /// The process's reduction count at crash time.
    pub reductions: Option<u64>,
    /// Memory consumed by this process in bytes (the emulator's `Memory:`
    /// line). `None` when the line is absent.
    pub memory_bytes: Option<u64>,
    /// Program counter, verbatim from the `Program counter:` line
    /// (e.g. `"0x... (mod:fun/arity + offset)"`).
    pub program_counter: Option<&'a str>,
    /// Pid of the process that spawned this one, verbatim from the
    /// `Spawned by:` line. Carried as text because OTP emits
    /// non-pid sentinels here for system processes (e.g. `"<>"`).
    pub spawned_by: Option<&'a str>,
    /// Internal state, verbatim from the `Internal State:` line.
    pub internal_state: Option<&'a str>,
    /// Unused words on the young heap (from `Heap unused:`).
    pub heap_unused: Option<u64>,
    /// Unused words on the old heap (from `OldHeap unused:`).
    pub old_heap_unused: Option<u64>,
    /// Virtual heap size for off-heap binaries (from `BinVHeap:`).
    pub bin_vheap: Option<u64>,
    /// Old virtual heap size for off-heap binaries (from `OldBinVHeap:`).
    pub old_bin_vheap: Option<u64>,
    /// Unused virtual heap size for off-heap binaries.
    pub bin_vheap_unused: Option<VHeapUnused>,
    /// Unused old virtual heap size for off-heap binaries.
    pub old_bin_vheap_unused: Option<VHeapUnused>,
}

pub enum VHeapUnused {
    Words(u64),
    Overflow,
}

pub enum SavedCall<'a> {
    Send,
    Receive,
    Timeout,
    Mfa(MfaArgs<'a>),
    Other(&'a str),
}

pub struct PortSummary<'a> {
    pub ports: Vec<PortEntry<'a>>,
}

pub struct PortEntry<'a> {
    pub port: erly_symbols::Port,
    pub state: PortState,
    pub connected_pid: Option<erly_symbols::Pid>,
    /// Driver name or "spawn_driver" string verbatim.
    pub driver: &'a str,
    /// Pids linked to this port.
    pub links: Vec<erly_symbols::Pid>,
    /// Hex-formatted task flag bitmask, verbatim from the `Task Flags:` line.
    pub task_flags: Option<&'a str>,
    /// Scheduler slot the port is assigned to (from `Slot:`).
    pub slot: Option<u64>,
    /// Monitor pids (space-separated; same shape as `links`).
    pub monitors: Vec<erly_symbols::Pid>,
    /// Suspended pids (space-separated).
    pub suspended: Vec<erly_symbols::Pid>,
    /// Registered name if the port has one (from `Registered as:`).
    pub registered_name: Option<erly_symbols::Atom>,
    /// Bytes received from the port (from `Input:`).
    pub input_bytes: Option<u64>,
    /// Bytes sent to the port (from `Output:`).
    pub output_bytes: Option<u64>,
    /// Queued bytes pending send (from `Queue:`).
    pub queue_bytes: Option<u64>,
    /// Port-specific data verbatim (from `Port Data:`).
    pub port_data: Option<&'a str>,
}

pub struct EtsTableSummary<'a> {
    pub tables: Vec<EtsTableEntry<'a>>,
}

pub struct EtsTableEntry<'a> {
    /// The pid that owns the table, when applicable.
    pub owner: Option<erly_symbols::Pid>,
    /// Named-table name if the table is registered, else None.
    pub registered_name: Option<erly_symbols::Atom>,
    /// Table type as the emulator emits it: "set", "ordered_set",
    /// "bag", "duplicate_bag", or others surfaced verbatim.
    pub table_type: &'a str,
    /// Number of objects.
    pub size: u64,
    /// Bytes consumed (derived from the emulator's `Words:` line,
    /// multiplied by the platform word size).
    pub memory_bytes: u64,
    /// Protection level: "public", "protected", or "private".
    pub protection: &'a str,
    /// Table identifier verbatim from the `Table:` line. Either a
    /// named-table atom or a `#Ref<...>` reference.
    pub table_id: Option<&'a str>,
    /// Number of hash buckets (from `Buckets:`).
    pub buckets: Option<u64>,
    /// Average chain length across all buckets
    /// (from `Chain Length Avg:`).
    pub chain_length_avg: Option<f64>,
    /// Maximum chain length (from `Chain Length Max:`).
    pub chain_length_max: Option<u64>,
    /// Minimum chain length (from `Chain Length Min:`).
    pub chain_length_min: Option<u64>,
    /// Standard deviation of chain lengths
    /// (from `Chain Length Std Dev:`).
    pub chain_length_std_dev: Option<f64>,
    /// Expected standard deviation of chain lengths
    /// (from `Chain Length Expected Std Dev:`).
    pub chain_length_expected_std_dev: Option<f64>,
    /// Whether the table is currently fixed (from `Fixed:`).
    pub fixed: Option<bool>,
    /// Whether object compression is enabled (from `Compressed:`).
    pub compressed: Option<bool>,
    /// Write-concurrency setting verbatim: `"true"`, `"false"`,
    /// or `"auto"` (from `Write Concurrency:`).
    pub write_concurrency: Option<&'a str>,
    /// Whether read concurrency is enabled
    /// (from `Read Concurrency:`).
    pub read_concurrency: Option<bool>,
}

pub struct DistributionSummary {
    /// Local node name, when distribution was active.
    pub local_node: Option<erly_symbols::NodeName>,
    /// Visible peer nodes (`=visible_node:Name`).
    pub visible_nodes: Vec<erly_symbols::NodeName>,
    /// Hidden peer nodes (`=hidden_node:Name`).
    pub hidden_nodes: Vec<erly_symbols::NodeName>,
    /// Nodes reachable but not currently connected
    /// (`=not_connected:Name`).
    pub not_connected_nodes: Vec<erly_symbols::NodeName>,
    /// Whether `=no_distribution` was emitted (i.e. the node
    /// crashed without joining a cluster).
    pub no_distribution: bool,
}

pub struct MemoryInfo {
    /// The OTP standard buckets, in bytes. Each is `Some` when
    /// present in the dump and `None` when absent (older OTP
    /// versions omit some).
    pub total: Option<u64>,
    pub processes: Option<u64>,
    /// Memory actually used by processes (subset of `processes`).
    pub processes_used: Option<u64>,
    pub system: Option<u64>,
    pub atom: Option<u64>,
    /// Memory actually used by atoms (subset of `atom`).
    pub atom_used: Option<u64>,
    pub binary: Option<u64>,
    pub code: Option<u64>,
    pub ets: Option<u64>,
    /// All other memory keys not pulled into a typed field.
    /// Order is preserved.
    pub other: Vec<(String, u64)>,
}

pub struct SectionIndex<'a> {
    /// Every `=tag` section the parser encountered, in source
    /// order, with byte offsets into the original input. Use
    /// `body_at` to retrieve the raw section body for sections
    /// the typed projections do not handle.
    pub sections: Vec<SectionRef<'a>>,
    pub source: &'a [u8],
}

#[derive(Copy, Clone)]
pub struct SectionRef<'a> {
    /// The literal tag name, e.g. "proc", "ets", "binary".
    /// Borrowed from the source bytes; no heap allocation.
    pub tag: &'a str,
    /// The post-colon identifier, when the section's tag has
    /// one (e.g. for `=proc:<0.42.0>`, the id is `<0.42.0>`).
    /// Borrowed from the source bytes.
    pub id: Option<&'a str>,
    /// Byte range in the source for the section's body
    /// (everything between this section's `=tag` line and the
    /// next `=tag` line or end-of-file).
    pub body_offset: usize,
    pub body_len: usize,
}

impl<'a> SectionIndex<'a> {
    pub fn body_at(&self, section: &SectionRef<'a>) -> &'a [u8];
    pub fn iter_sections(&self, tag: &str) -> impl Iterator<Item = &SectionRef<'a>>;
}

/// Per-section bloom filter used by `CrashDump::sections_containing_atom`.
///
/// Built during `from_bytes` by scanning term-section bodies for
/// `A<hex_len>:<name>` atom tokens. `sections_containing_atom` consults
/// the filters to skip sections that definitely do not contain the named
/// atom; false positives are possible, false negatives are not.
///
/// Exported so the cross-process heap resolver (Open Q5) and similar
/// analysis tools can drive atom-search without re-running `from_bytes`.
pub struct AtomHints { /* ... */ }

impl AtomHints {
    /// Create an empty (all-zero) hints set.
    pub fn new() -> Self;

    /// Scan `body` for `A<hex_len>:<name>` tokens and record each
    /// atom name's hash into the filter for `body_offset`. Sections
    /// with no atoms are not stored (false-positive bias at lookup).
    pub fn scan_section(&mut self, body_offset: usize, body: &[u8]);
}

pub enum ProcessState {
    Running,
    /// Process is ready to run but not yet executing. OTP's internal name
    /// for this state is `am_runnable`; the crash dumper writes it as
    /// `"Scheduled"` (per `erl_process_dump.c::dump_process_state`).
    Scheduled,
    Waiting,
    Suspended,
    Garbing,
    Exiting,
    NonExisting,
    Undefined,
    /// Verbatim string for shapes the parser does not classify.
    Other(String),
}

/// `PortState` is a struct carrying a bitfield of `PortFlag` values.
pub struct PortState {
    /// The set of well-known flags present on this port.
    pub flags: std::collections::BTreeSet<PortFlag>,
    /// Verbatim original value when OTP emits the no-flags `0x0` sentinel
    /// or any unrecognised bit token. `None` when every token was a
    /// well-known flag name.
    pub raw: Option<String>,
}

/// Individual flag bits extracted from the emulator's port-state bitmask.
/// Reference: `erts/emulator/beam/erl_port.h` port-state flag constants.
pub enum PortFlag {
    Connected,
    Exiting,
    Distribution,
    BinaryIo,
    SoftEof,
    Closing,
    SendClosed,
    LinebufIo,
    Free,
    Initializing,
    PortSpecificLock,
    Invalid,
    Halt,
}

/// One frame from the `=proc_stack` / stack section of a process.
pub struct StackFrame {
    /// Frame address, verbatim (e.g. `"0x00007fa9f8181f08"`).
    pub address: String,
    /// Raw return-info annotation before the parenthesised MFA.
    /// `None` when the line lacks this prefix.
    pub return_info: Option<String>,
    /// `module:function/arity [+ offset]` extracted from the
    /// parenthesised portion, when present and not a sentinel.
    pub mfa: Option<String>,
}

/// Discriminates dirty CPU schedulers from dirty I/O schedulers.
/// Used as a field in `DirtySchedulerInfo` and `DirtyRunQueue`.
pub enum DirtySchedulerType {
    /// Dirty CPU scheduler (long-running CPU-bound work).
    DirtyCpu,
    /// Dirty IO scheduler (long-running IO-bound work).
    DirtyIo,
}

pub struct MfaArgs<'a> {
    pub module: erly_symbols::Atom,
    pub function: erly_symbols::Atom,
    /// Either a list of arguments rendered as Erlang source, or
    /// a numeric arity when the emulator omits the args list.
    pub args: MfaArgsKind<'a>,
}

pub enum MfaArgsKind<'a> {
    /// The emulator emitted the spawn args in source form.
    Source(&'a str),
    /// The emulator emitted only the arity. Capped at the `u8`
    /// range (0-255); arities outside that range parse as
    /// `Source` carrying the raw arity digits as a borrowed
    /// slice. Real OTP code does not produce arities above
    /// 255 -- the cap is a structural narrowing, not a
    /// truncation.
    Arity(u8),
}
```

### Error type

```text
pub enum CrashDumpError {
    /// Bytes are not valid UTF-8.
    InvalidUtf8 { offset: usize },

    /// The first non-empty line is not the canonical
    /// `=erl_crash_dump:0.5` (or similar) header tag.
    MissingHeader,

    /// A required header field (created, slogan, system_version,
    /// or thread) was absent.
    MissingHeaderField { field: &'static str },

    /// The dump is structurally not a crash dump: header `Atoms`
    /// field is not a u32, or the declared atom count exceeds the
    /// 10M sanity cap. Per-line malformed values inside a section
    /// body do **not** raise `SectionShape`; they record a
    /// `ParseWarning` and skip the line.
    SectionShape {
        tag: &'static str,
        line: u32,
        detail: String,
    },

    /// The dump was truncated: the `=end` marker is missing AND
    /// the final section's body looks incomplete (e.g. mid-line
    /// at EOF). Truncation alone (no `=end`) is informational
    /// and surfaces via [`CrashDump::is_truncated`]; this error
    /// fires only when the truncation prevents typed extraction
    /// of a header field.
    TruncatedAtRequiredField { tag: &'static str },
}
```

`CrashDumpError` implements `std::error::Error` and `Display`.

### Parse warnings

```text
/// Non-fatal degradation recorded during typed-section parsing.
pub struct ParseWarning {
    /// Section tag the malformed line belonged to (e.g. `WarningTag::Memory`).
    pub tag: WarningTag,
    /// Line number within the section body (0 = first line).
    pub line: u32,
    /// Human-readable description of why the line was skipped.
    pub detail: String,
}
```

Surfaced via `CrashDump::parse_warnings()`. Crash dumps in the
wild are unregenerable; rejecting the whole dump because one
line's value will not parse is the wrong default. Each of the
soft-failing per-section parsers pushes a `ParseWarning` and
continues; callers who care can inspect the slice. Process queue length,
stack-plus-heap words and reductions are `None` when their line is
missing or malformed, and `Some(0)` when it explicitly says zero.

### Truncation handling

```text
impl<'a> CrashDump<'a> {
    /// True when the dump lacks the canonical `=end` marker.
    /// Most real-world dumps from disk-full or out-of-memory
    /// failures lack it; callers should not treat truncation
    /// as a hard error unless they need a specific section that
    /// did not finish writing.
    pub fn is_truncated(&self) -> bool;
}
```

A truncated dump is *parseable* up to the point of truncation;
typed projections fall back to defaults when their feeding
section is incomplete. The same skip-and-continue discipline
applies to per-line malformed values inside a section body --
a memory line whose value will not parse as a u64, an atom
line that exceeds the OTP 255-byte cap, a `=mod:Name` section
whose id is not a valid atom, and similar cases are recorded
as [`ParseWarning`]s on the resulting `CrashDump` (surfaced
via [`CrashDump::parse_warnings`]) and the line is skipped;
hard errors stay for "this isn't a crash dump" shapes
(missing header, atom-count cap exceeded, header Atoms field
not a u32). This matches `crashdump_viewer`'s own behaviour:
it shows what is readable and marks the dump as truncated in
the header.

## Out of scope

### Out of domain

- **Text-format rendering of crash dumps.** The crate reads
  the OTP text format and ships a `CrashDumpBuilder` for
  constructing `CrashDump` values in memory (the producer-side
  door for `erly-crashdump-encode`). It does not render the
  text format itself; that is `erly-crashdump-encode`'s domain.
  The split keeps the reader's parsing surface separate from
  the encoder's rendering surface while sharing the value model.
- **Live runtime introspection.** The crate parses files;
  it does not connect to live nodes. Runtime introspection
  is `erly-cluster`'s domain.
- **Crashdump rendering.** No `Display` for `CrashDump` that
  emits the original text format. Callers wanting prose
  render their own.
- **Crashdump diff.** A `diff_dumps(left, right)` analogue to
  `erly-beam-diff` is plausible but lives in a future separate
  crate. Out-of-domain: diff is a comparison concern built on
  top of two parsed values, not a parsing concern; a focused
  `erly-crashdump-diff` sibling is the right shape if the need
  arises.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Hash-table / index-table internal counts.** `=hash_table:Name`
  and `=index_table:Name` carry emulator-internal hash bucket
  fill rates. v0.1 surfaces them via the section index; typed
  projection is deferred. *Engineering reason:* `crashdump_viewer`
  has no accessor that extracts these fields, so there is no
  OTP-side oracle to differential-test a typed projection
  against. Modelling the bucket-fill semantics from the text
  alone risks encoding the emulator's private invariants
  incorrectly with no oracle to catch the drift; the section
  index gives callers the raw bytes to post-process.
- **Per-term differential oracle.** The differential oracle
  validates section counts (heap entries, message counts,
  dictionary counts, etc.) but not the per-term decoded shape.
  Term-tag correctness is validated via constructed-input unit
  tests cited to `erl_process_dump.c`'s encoding rules. A
  fuller per-value differential against `crashdump_viewer.erl`'s
  `expand_proc_heap_dump` paths is engineering-bounded: it
  needs a probe that emits stable resolved-value digests, which
  is its own focused chunk. Lands when the constructed-input
  tests are shown to miss a shape that reaches production.
- **Older-than-OTP-26 dumps.** v0.1 targets OTP 26+ crash dump
  format. Older OTP versions emit subtly different fields;
  back-compat is deferred. *Engineering reason:* multi-toolchain
  fixture infrastructure (the `cargo xtask gen-<crate>-fixtures
  --otp <vsn>` pipeline) is not yet in the workspace; fixtures
  against pre-26 OTP cannot be generated or committed until that
  xtask chunk lands (same blocker as erly-trace-events and
  erly-beam-format multi-version fixtures).
- **Differential oracle for older OTP versions.** The oracle
  runs against the `mise.toml`-pinned OTP. Cross-version
  validation is deferred per the `erly-beam-diff` precedent
  (multi-toolchain build pipeline question).

## Definition of done for v0.1

- `CrashDump`, `CrashDumpHeader`, `AtomTable`,
  `LoadedModulesSummary`, `ProcessSummary`, `PortSummary`,
  `EtsTableSummary`, `DistributionSummary`, `MemoryInfo`,
  `SectionIndex`, and their nested types implemented.
- `from_bytes` implemented; total over input shape; returns
  `Result`; never panics on user input.
- `CrashDumpError` with all variants reachable via unit
  tests.
- Real-fixture corpus: at minimum three committed
  crash dump fixtures under
  `crates/erly-crashdump/tests/fixtures/`:
  - `minimal.dump`: a small synthetic crash dump generated by
    `erlang:halt("test crash")` on a fresh node. Exercises
    every required header field and the basic section set.
  - `with-distribution.dump`: a **hand-crafted** fixture with
    synthetic `=visible_node`, `=hidden_node`, `=not_connected`
    sections. Cluster-dump automation is brittle (EPMD port
    conflicts, connect-time races); see
    `tests/fixtures/README.md` for the manual regeneration
    procedure.
  - `with-many-processes.dump`: a dump from a node that
    spawned >1000 processes, exercising the process-table
    parser at non-trivial scale.
  Fixtures regenerate via `cargo xtask gen-crashdump-fixtures`
  which spins up an ephemeral OTP node, triggers a dump, and
  copies the result. Generation is hermetic: the node spawns
  with `-noshell -no_epmd`, runs a known halt sequence, and
  exits.
- Differential oracle per ADR 0008: a probe escript drives
  `crashdump_viewer:start_link/1` and emits typed-extracted
  fields (atoms, modules, processes, ports, ETS, distribution,
  memory) as a TOML digest. `minimal.dump` and
  `with-many-processes.dump` have OTP-extracted oracle entries.
  `with-distribution.dump` has a **hand-curated** oracle entry
  (plausible values that exercise the distribution-section
  parser; not OTP-extracted because `crashdump_viewer` cannot
  meaningfully read the hand-crafted synthetic fixture). The
  carve-out is documented in `crashdump_oracle.toml`.
  Probe lives at `crates/xtask/oracles/crashdump/probe.erl`;
  digest at `crates/erly-crashdump/tests/fixtures/crashdump_oracle.toml`.
- Section-index property tests: every section in the source
  is indexed; the body offsets / lengths sum to the file size
  minus the line-tag bytes; iter_sections by tag returns the
  same entries that the full index has with that tag.
- Per-section unit tests covering each typed projection's
  "wrong shape" failure path.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied crash dump bytes from the user's own
emulator. Same-access caveat applies: a user analysing their
own node's crash. The parser fails clean on malformed input
(returns `Err`, never panics) but does not defend against
adversarial input designed to exhaust resources -- per the
trust model, that is out of scope.

Truncation is *not* an error condition; it is a fact of
real-world dumps (disk-full, container-killed) and is exposed
via `is_truncated()`.

## Performance budget

- Workload: per-crash-dump-file. Sizes range from a few hundred
  KB (small library application crash) to multiple GB (large
  production node with millions of processes / large heaps).
  The section index scans the bytes once and retains only the
  current open section while walking body lines; its auxiliary
  memory scales with section count, not source line count.
  Eager projections over one tag select their relevant bucket
  from the secondary index, and lazy id lookups scan only sections
  carrying the requested tag rather than the whole dump. Multi-tag
  projections retain source-order scans where diagnostic ordering
  is observable.
  Allocation is one `Vec` per typed projection plus a
  `SectionIndex` of borrows. Verbatim process text, including
  program counters, spawning identities, and internal state,
  borrows directly from the source. The process projection
  reserves its result vector from the process-tag bucket length.
  Process and port link-list entries stream from source slices
  without a temporary split vector. Verbatim ETS table identities
  and write-concurrency settings also borrow from their sections.
  Port, ETS, process-stack, allocator, and timer projections
  reserve their result vectors from their tag-bucket lengths.
  Full term materialization does the same for process heaps,
  messages, dictionaries, and binaries.
- Budget: linear in file size, under 2 seconds per GB on a
  modern machine for the typed-projection pipeline. The
  section-index build is the hot path; per-line parsing of
  typed projections is post-index.
- Benchmarks: a `criterion` bench against a synthetic 100MB
  fixture earned at v0.1 because the multi-GB workload is
  realistic and unbounded growth would surface only at scale.
  The bench measures `from_bytes` end-to-end, plus eager parse
  and lazy id lookup on a section-dense dump; the budget asserts
  a 100MB dump parses in under 200ms on the CI host.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs (missing header, truncated mid-section, atom-
  count cap exceeded). Per-typed-projection happy-path tests
  with hand-crafted minimal dumps (a `MemoryInfo`-only fragment,
  a single-process fragment, etc.). Skip-and-warn discipline is
  covered per soft-failing tag (`memory`, `atoms`, `mod`,
  `visible_node`, `proc`, `port`, `proc_heap`, `proc_messages`,
  `proc_dictionary`): one malformed-line case per tag asserts the
  section keeps loading the valid lines, the bad line is dropped,
  and a matching `ParseWarning` is returned alongside the decoded
  value (or accumulates via `load_all_terms`).
- **Real fixtures.** Three committed crash dumps. Tests assert
  per-fixture: header field values, process count, ETS table
  count, distribution shape. The pinned `minimal.dump` atom table
  includes quoted uppercase and escaped-backslash names; assertions
  require the original names without OTP's display quoting.
- **Quoted atom grammar.** Constructed inputs cover the full escape
  subset emitted by `erl_printf_term.c::print_atom_name` (`\\'`,
  `\\\\`, `\\n`, `\\f`, `\\t`, `\\r`, `\\b`, `\\v`, and
  three-digit octal), the empty atom, raw UTF-8, and malformed quoted
  rows degrading to `ParseWarning` rather than fabricated atom names.
- **Differential oracle.** Per ADR 0008. Probe drives
  `crashdump_viewer` and emits a TOML digest; our parser's
  output matches. Regenerate via
  `cargo xtask gen-crashdump-oracle` against `mise.toml`-pinned
  OTP.
- **Property tests.** Section-index invariants
  (offset/length-sum, tag-iteration consistency, no overlapping
  bodies). `from_bytes` total: never panics on any byte
  sequence (proptest-generated; clipped to a max length to keep
  test time bounded).
- **No fuzz target at v0.1.** The proptest covering "never
  panics on any byte sequence" is the close-substitute. A
  cargo-fuzz target lands when a proptest failure surfaces a
  shape proptest cannot generate.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. The borrowed
`CrashDump<'a>` shape is intentional: zero-copy where the
input is already in memory, with the caller choosing whether
to materialise owned data. Std-only plus `erly-symbols` and
`base64` (used by the term decoder for heap-binary and
distributed-external term payloads). `erly-etf` is not a direct
dep: the emulator's crash-dump term-text format differs from ETF.
No `unsafe`, no panics on user input.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and pulls in the matching feature on
`erly-symbols`. `SectionIndex::source` is skipped during
serialization (the bytes are the input the caller holds; including
them would dominate the output). `CrashDumpError` is intentionally
**not** serde-derived -- errors are produced during parsing and
returned at the call site, not persisted.

## Open questions

1. **Pid / Port format compatibility.** The crash dump renders
   pids as `<0.42.0>` and ports as `#Port<0.4>`. These are
   not the canonical OTP-26 dist-protocol shapes
   `erly-symbols::Pid` carries (which include a `creation`
   field the textual format does not emit). v0.1 synthesises
   `creation = 1` as a sentinel for crashdump-origin pids and
   ports. ADR 0012 makes any `u32` value (including 0) valid;
   the choice of 1 keeps crashdump-origin identifiers
   distinguishable from live local-encoding identifiers
   (which carry creation=0 per OTP's
   `DFLAG_LOCAL_EXT`/`DFLAG_ETS_COMPRESSED` paths). The
   distinction is internal to erly-crashdump callers; the
   API surface communicates the origin separately.
2. **Atom-table cap.** A pathological dump could declare
   `atom_count: u32::MAX`; v0.1 rejects allocations above a
   sanity cap (e.g. 10M atoms) with `SectionShape`. The cap is
   a correctness bound, not a security limit; it prevents
   accidental OOM on a corrupted dump.
3. **Section-tag tag namespace.** v0.1 enumerates the tags
   from `crashdump_viewer.erl`'s `tag_to_atom/1`. New OTP
   versions may add tags; the section index carries them as
   `Other` (any unknown tag flows into `SectionRef.tag` as the
   raw string). Typed projections do not yet handle them.
4. **Synthetic-dump generator hermeticity.** The
   `gen-crashdump-fixtures` xtask spawns an OTP node and
   triggers a dump. Test-host instability (e.g. EPMD already
   running, port collisions) could break regeneration. Mitigation:
   the xtask uses `-no_epmd -name nonode@nohost`. If this
   proves brittle, the fallback is to commit pre-built fixtures
   without a regeneration recipe (a precedent erly has
   declined elsewhere). v0.1 ships with regeneration; if
   problems surface, revisit.
5. **Cross-process heap resolution as a sibling crate.** The
   erly-crashdump-inspector engine has a `HeapResolver` that
   walks every process heap and the literal area to build a
   global `addr -> HeapEntry` map, then resolves
   `TermValue::HeapPointer(addr)` recursively. This is genuinely
   a toolbox primitive -- any tool reading process state needs
   it -- and is a candidate for a sibling crate. Sibling is
   the leading shape: per ADR 0010 it's a view crate (structural
   computation over already-validated heap data), inherits the
   crashdump oracle, and keeps the format-reader's surface narrow.
6. **Per-term differential oracle.** The current oracle digests
   section counts but does not validate per-term decoded shape
   against `crashdump_viewer:expand_proc_heap_dump/2` (or
   equivalent). Tag-shape correctness is exercised by 32
   constructed-input unit tests cited to `erl_process_dump.c`'s
   encoding rules. A test-only round-trip property (encode a
   `TermValue` / `HeapEntry`, decode, assert equality) lands as
   a small follow-on; a fuller per-value differential against
   `crashdump_viewer` is engineering-bounded and tracked in
   *Out of scope, Deferred*.

## Notes on design choices

Five load-bearing decisions:

- **Section index + typed projections, not "everything typed."**
  The crashdump format has 25+ section tags, several of which
  encode emulator-internal state in custom text formats. v0.1
  ships typed projections for the seven highest-value summary
  sections (header, atoms, loaded modules, processes, ports,
  ETS tables, distribution, memory) and surfaces every other
  section via the index for caller post-processing.
  Tool-builder test: the typed projections cover the questions
  a triage-dashboard, a CI-failure-grepper, or a node-postmortem
  tool asks first; the section index gives a programmatic
  escape hatch for the rest. Shipping typed projections for
  all 25 tags would multiply the v0.1 surface and oracle
  burden without clear caller benefit.
- **Borrowed `CrashDump<'a>` for zero-copy reads.** Crash dumps
  can be multi-GB; copying every borrowed string into owned
  data would multiply memory usage. The borrow shape lets
  callers choose the materialisation cost. Owned forms (e.g.
  `String` for `header.slogan`) are used where the raw bytes
  pass through utf8-validation that the borrow couldn't avoid.
- **`crashdump_viewer.erl` as the load-bearing reference.** The
  format documentation is informal; the parser source is
  authoritative. Where they disagree (and they do, especially
  on field ordering within a section), source wins. The
  oracle pins this: any divergence between our parser and
  `crashdump_viewer`'s output surfaces as a failed differential
  test.
- **Lazy term-section decode.** `from_bytes` parses cheap
  sections eagerly (header, atoms, processes, ports, ETS,
  schedulers, allocators, timers, stacks, funs, memory,
  distribution) but skips term-decoded sections (`=proc_heap`,
  `=proc_messages`, `=proc_dictionary`, `=persistent_terms`,
  `=literals`, `=binary`). The corresponding fields on
  `CrashDump` start empty; callers materialise on demand via
  `parse_proc_heap` / `iter_proc_heaps` / friends, or populate
  every field at once with `load_all_terms`. The split keeps the
  upfront parse cost flat (sub-second on multi-GB dumps for the
  cheap-section tier) without forcing two entry points; a TUI
  can open a 2GB dump fast and decode heap data only when the
  user clicks a process.
- **Atom-search hint bloom filter.** During the index pass we
  scan term-section bodies for `A<hex_len>:<name>` tokens and OR
  each name's hash into a 256-bit per-section bloom filter
  (`AtomHints`). `cd.sections_containing_atom(name)` consults
  the filter to skip sections whose hint says the atom is
  definitely absent. False positives are possible by design;
  false negatives are not. Width and hash were chosen for
  near-zero build cost (single byte-scan during index) at
  acceptable per-section memory (32 bytes); a dump with 10k
  term sections costs 320KB total, dominated by the dump's own
  size. False-positive rate degrades as the number of distinct
  atoms in a section approaches the filter's saturation point:
  with a single hash into 256 bits, sections carrying more than
  ~50 distinct atoms tend toward "always positive" (no skip
  benefit) -- which is the right behaviour for atom-dense
  sections like `=atoms` that any atom search would have to read
  anyway. The filter pays off on the long tail of small term
  sections (typical `=proc:Pid`, `=ets:Id` bodies carry under
  20 distinct atoms) where most sections genuinely do not
  mention the searched name.

### Frame registers

`StackRegister { name: String, value: String }` keeps each register as
written. `StackRegisters { top: Vec<StackRegister>, frames:
Vec<Vec<StackRegister>> }` separates the top registers from the groups
after each existing stack frame. Missing sections return `None`; partial
sections keep the registers read. Heap pointers remain unresolved.

### Reference keys

`RefKey { node: Atom, ids: [u32; 5] }` compares references across dump
text and external format. `from_text(text, local_node) -> Option<RefKey>`
reverses OTP's written id words, rejecting remote channels and all-zero
placeholders. `from_ref(&Ref) -> RefKey` pads the encoded words with zeros.
Creation is absent from the text and is excluded from equality. The crate
re-exports `Ref` alongside the other identity types.

### Monitor references

`LinkMonitor { target: LinkMonitorTarget, reference: String, key:
Option<RefKey> }` retains outgoing process monitors. `LinkMonitorTarget`
is `Pid(Pid)`, `Unresolved { channel: u32, id: u32, serial: u32 }`, or
`Name { name: Atom, node: Atom }`. Nonzero pid channels resolve through
the matching visible, hidden or not-connected section's `Name:` line;
a missing name leaves the pid unresolved, never local. Existing
`ProcessEntry.monitors` remains unchanged. Malformed entries, ports
and incoming monitors are skipped. Missing process sections return
`None`; sections without outgoing monitors return an empty list.
