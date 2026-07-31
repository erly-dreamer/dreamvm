# erly-trace-events

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols`,
`erly-etf`)

## What this crate is

A reader for the binary trace event format produced by
`erlang:trace/3` together with `dbg:trace_port(file, ...)` (and
the related `ip` port, when its captures land on disk). Input is
the raw bytes of a trace file (typically a few-MB to a few-GB
stream of frames written by the trace port driver). Output is
an iterator of typed `TraceEvent` values, each one a fully
decoded send / receive / call / spawn / gc / running / port /
seq_trace / drop event keyed on `erly-symbols` identities. The
crate decides nothing about *why* a trace is interesting; it
surfaces the *shape* of the events, normalised once so callers
do not redo the per-tag tuple-shape sifting work.

This is the first crate of phase 9 (forensics and
observability extras). The forcing function is the toolbox-grade
test: anyone writing a trace-replay tool, an interactive
post-mortem, a profile flame-graph generator, a custom
`dbg`-style filter, or a CI test-failure trace inspector reaches
for a typed trace-event reader as their first hour of work. The
OTP `dbg:trace_client(file, ...)` callback API is geared toward
streaming display in a live shell; programmatic callers end up
re-implementing the per-tag tuple matching by hand. This crate
replaces that hand-rolled matching with a typed value.

Reference: `~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`
(canonical reference for the binary file framing -- `read_term/2`
at lines 2667-2693 defines the `Op || Size:32` header and the
Op == 0 (term) / Op == 1 (drop) discriminator),
`~/github/erlang/otp/erts/preloaded/src/erl_tracer.erl` lines
207-232 (enumerates 27 of the 28 trace tags; `gc_max_heap_size` is
absent from that type spec but is a real emitter-side tag documented
in `lib/kernel/src/trace.erl:581-586` and emitted from
`erl_gc.c:3767`), and
`~/github/erlang/otp/erts/emulator/beam/erl_trace.c` (canonical
reference for the per-tag payload shapes; load-bearing emitter
functions include `trace_send` ~777, `trace_receive` ~854,
`seq_trace_output_generic` ~968, `erts_call_trace` ~1173,
`trace_proc_spawn` ~1384, `trace_gc` ~1439, `trace_port_send`
~2221, `trace_sched_ports` ~2299 -- comments above each
`trace_*` function are authoritative). The OTP `erlang:trace/3`
man page documents the
external contract; where doc and source disagree, the source
wins.

This crate IS a format-reader crate; ADR 0008's
differential-oracle discipline applies. The oracle compares our
parsed output against fields extracted by a probe escript that
drives `dbg:trace_client(file, fun handler/2)` against each
fixture and emits a structured digest. Our parser's output is
asserted to match that digest. Round-trip is *not* a property:
this is a read-only crate (writing trace files is out of
domain; emulator-side tracers do that).

## Scope

A single crate exposing three entry points: `probe(bytes)` is a
cheap structural check for format detection (per ADR 0018);
`frames(bytes)` iterates the binary file framing and yields raw
`Frame` values (either a term-carrying frame with the
still-undecoded ETF payload borrowed from the input, or a `Drop`
frame from an Op == 1 header); and `parse_event(term)` consumes a
single `erly_etf::Term` and returns a typed `TraceEvent`. Together
they cover the two caller shapes: replay tools that want
event-by-event semantics, and lower-level tools that want to
inspect the framing (drop counts, raw ETF bodies for unknown
tags, byte offsets) without committing to per-tag decoding.

### Input shape

```text
/// Cheap structural probe for format detection (ADR 0018).
/// Returns `true` for Op-framed bytes that are NOT fprof-shaped
/// (mutual exclusion: any bytes erly_fprof::probe accepts are
/// rejected here). Never panics, never allocates, never parses.
///
/// Known cross-family overlap: disk_log files begin with a 5-byte
/// header that satisfies the Op==1 + 4-byte-size shape this probe
/// accepts. Callers should run `erly-disk-log::probe` before
/// this one in detection ladders. Hard-coding a disk_log-specific
/// rejection would couple this crate to an unrelated format.
pub fn probe(bytes: &[u8]) -> bool;

/// Iterate the binary file framing without ETF decoding.
/// Errors are per-frame; the iterator stops on the first error.
/// Use `iter_frames` for the resilient iterator with resync.
pub fn frames(bytes: &[u8]) -> Frames<'_>;

pub struct Frames<'a> { /* private */ }

impl<'a> Iterator for Frames<'a> {
    type Item = Result<Frame<'a>, TraceError>;
    fn next(&mut self) -> Option<Self::Item>;
}
impl FusedIterator for Frames<'_> {}

/// Streaming framing iterator with byte-level resync (ADR 0020).
/// On framing error the scanner searches for the next candidate
/// frame header rather than halting.  Yields
/// `StreamItem::Corruption { bytes_skipped, cause }` when a
/// candidate is found, or `StreamItem::Error` if none exists
/// before end-of-input.
pub fn iter_frames(bytes: &[u8]) -> FrameStream<'_>;

pub struct FrameStream<'a> { /* private */ }

impl<'a> Iterator for FrameStream<'a> {
    type Item = StreamItem<Frame<'a>>;
    fn next(&mut self) -> Option<Self::Item>;
}
impl FusedIterator for FrameStream<'_> {}

/// Decode a single `erly_etf::Term` into a typed `TraceEvent`.
/// Pure; never panics on user input.
pub fn parse_event(term: erly_etf::Term) -> Result<TraceEvent, TraceError>;

/// Convenience: decode the raw ETF body bytes of an Op==0 frame
/// (without the preceding Op/Size header) directly to a typed
/// `TraceEvent`. Runs `erly_etf` decode + `parse_event` in one call.
/// For callers that have already framed and sliced their own body
/// bytes -- e.g. custom framing adapters or `frames()` callers
/// that want to decode a specific frame without going through the
/// full decoded `Term`.
pub fn decode_event(body: &[u8]) -> Result<TraceEvent, TraceError>;

/// Convenience: iterate frames, decode each `Frame::Term`'s
/// payload via `erly_etf`, and feed the result through
/// `parse_event`. Op==1 `Drop` frames surface as
/// `TraceEvent::Drop`. In-band `{drop, N}` terms (Op==0
/// frames carrying the ETF term `{drop, N}`) are also
/// normalised to `TraceEvent::Drop(N)` by `parse_event`.
/// Errors at either layer surface as `Err(TraceError)`; the
/// iterator stops on the first error.  Use `event_stream`
/// for the resilient iterator.
pub fn events(bytes: &[u8]) -> Events<'_>;

pub struct Events<'a> { /* private */ }

impl<'a> Iterator for Events<'a> {
    type Item = Result<TraceEvent, TraceError>;
    fn next(&mut self) -> Option<Self::Item>;
}
impl FusedIterator for Events<'_> {}

/// Streaming event iterator with byte-level resync (ADR 0020).
/// Yields `StreamItem<TraceEvent>`:
/// - `Event(ev)`: successfully decoded trace event.
/// - `Error(e)`: well-framed body that failed ETF decode or
///   typed-event projection.  Iterator continues from the next
///   frame.
/// - `Corruption { bytes_skipped, cause }`: framing was lost;
///   the scanner found the next candidate frame header.  Caller
///   should treat the gap as a timing discontinuity.
pub fn event_stream(bytes: &[u8]) -> EventStream<'_>;

pub struct EventStream<'a> { /* private */ }

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<TraceEvent>;
    fn next(&mut self) -> Option<Self::Item>;
}
impl FusedIterator for EventStream<'_> {}
```

All four iterators are `FusedIterator`. The fail-fast pair stop
permanently at the first error (`Events` latches a `done` flag;
`Frames` parks its cursor at end-of-input on every error arm) and the
resync pair latch `done` once the scanner runs out of input, so none
of them ever resumes after returning `None`. The property was already
pinned by the halt tests; the impls make it part of the contract.

The `Frames` / `Events` iterators borrow from the input slice
to keep the allocation profile flat. Per-frame ETF decoding
allocates the `Term` tree (owned by the iterator yield); the
file framing itself is a borrowed view.

The crate reads from a `&[u8]`. File I/O, mmap, and
streaming-from-socket live in the caller per the sans-io
discipline (ADR 0002). Tools that need to stream a multi-GB
trace file without loading it whole, or pull from a live
`dbg:trace_port(ip, ...)` TCP source, compose with
`erly-tracer-client`, which drives the identical wire format
from any `Read` source (`BufReader<File>` for on-disk files,
`TcpStream` for the IP trace port).

### Output shape

```text
/// One frame from the binary file format. Returned by `frames`
/// before ETF decoding has happened.
pub enum Frame<'a> {
    /// An Op == 0 frame: the body is `Size` bytes of ETF.
    /// `payload` borrows from the input slice.
    Term { payload: &'a [u8] },
    /// An Op == 1 frame: a drop count. The header's `Size`
    /// field carries the number of dropped messages; there is
    /// no body.
    Drop { dropped: u32 },
}

/// A decoded trace event. Either a normal trace, a drop
/// notification (from an Op == 1 frame or an in-band
/// `{drop, N}` term), or a sequential trace event.
pub enum TraceEvent {
    Trace(TraceMessage),
    Drop(u32),
    SeqTrace(SeqTraceMessage),
}

/// A normal `{trace, ...}` or `{trace_ts, ...}` message.
pub struct TraceMessage {
    pub tracee: Tracee,
    /// `Some` when the original tuple was `trace_ts`, `None`
    /// when it was `trace`. Tracers configured without the
    /// `timestamp` / `monotonic_timestamp` /
    /// `strict_monotonic_timestamp` flag emit `trace`; with
    /// any of those flags set the emulator emits `trace_ts`
    /// and the timestamp is the tuple's last element.
    pub timestamp: Option<Timestamp>,
    pub event: TraceEventKind,
}

/// A `{seq_trace, Label, SeqInfo}` or
/// `{seq_trace, Label, SeqInfo, Timestamp}` message.
pub struct SeqTraceMessage {
    pub label: SeqLabel,
    pub timestamp: Option<Timestamp>,
    pub info: SeqTraceInfo,
}

/// Either a process pid or a port. The two are kept distinct
/// because most tags only legitimately apply to one or the
/// other; mixing them at the type level loses information that
/// the emulator carried.
pub enum Tracee {
    Pid(erly_symbols::Pid),
    Port(erly_symbols::Port),
}

/// A timestamp as it appeared on the wire. The three variants
/// correspond to the three timestamp flags exposed by
/// `erlang:trace/3`.
pub enum Timestamp {
    /// `{MegaSec, Sec, MicroSec}`, the `erlang:now()` style
    /// tuple emitted under the `timestamp` flag.
    NowStyle { mega_seconds: u32, seconds: u32, micro_seconds: u32 },
    /// A native-monotonic integer, emitted under the
    /// `monotonic_timestamp` flag. Units are
    /// `erlang:system_info(time_unit)`-relative; callers that
    /// need wall-clock absolute time apply the system offset
    /// themselves.
    Monotonic(i64),
    /// `{MonotonicTime, UniqueInteger}`, emitted under the
    /// `strict_monotonic_timestamp` flag. The unique integer is
    /// strictly monotonic across all events on a single VM.
    StrictMonotonic { monotonic: i64, unique: i64 },
}

/// One enum per trace-tag *kind*, covering all known emitter-side
/// tags. `erl_tracer:trace_tag()` (lines 207-232) enumerates 27 tags
/// across eight groups; `gc_max_heap_size` (documented in
/// `trace.erl:581-586`, emitted from `erl_gc.c:3767`) is absent from
/// that type spec but is a real tag this crate handles. Each variant
/// carries the tag-specific payload shape from `erl_trace.c`.
pub enum TraceEventKind {
    // -- send group --

    /// `{trace, Pid, send, Msg, To}` or the 6-element form
    /// `{trace, Pid, send, Msg, To, PamResult}` emitted when a
    /// `send`-flag match spec is active (`erlang:trace_pattern(send,
    /// MatchSpec, [])` enables it; OTP `erl_trace.c:3252-3278`).
    Send {
        message: erly_etf::Term,
        to: SendTarget,
        /// PAM match-spec result; `None` for the standard 5-element
        /// form, `Some(term)` for the 6-element form.
        pam_result: Option<erly_etf::Term>,
    },
    /// `{trace, Pid, send_to_non_existing_process, Msg, To}`.
    SendToNonExistingProcess { message: erly_etf::Term, to: SendTarget },

    // -- receive group --

    /// `{trace, Pid, receive, Msg}` or the 5-element form emitted
    /// when a `receive`-flag match spec is active. The `message`
    /// field is a typed `ReceiveMessage` that distinguishes:
    /// confirmed mailbox consumption, confirmed after-N timeout-
    /// branch (5th-element PAM Node == `clock_service` AND
    /// `Msg == timeout`), and the undiscriminated `timeout`-atom
    /// case from traces without the match-spec setup.
    /// See `ReceiveMessage` for the full discriminator logic.
    Receive { message: ReceiveMessage },

    // after the TraceEventKind enum -- supporting type:

    /// Typed classification of a `receive` trace event.
    pub enum ReceiveMessage {
        /// Confirmed real consumption from the mailbox. Either the
        /// 5th-element PAM Node is not `clock_service` (or Msg is
        /// not `timeout`), or the 4-element form carries a message
        /// other than the literal atom `timeout`.
        Consumed(erly_etf::Term),
        /// Confirmed `receive ... after N` timeout-branch. The
        /// 5th-element PAM Node was `atom("clock_service")` AND
        /// Msg was `atom("timeout")`. Both conditions together
        /// uniquely identify ERTS's after-N timeout path.
        TimeoutBranch,
        /// 4-element wire shape with `Msg == atom("timeout")`.
        /// Ambiguous: real `Pid ! timeout` or timeout-branch from
        /// a trace captured without the match-spec setup.
        UndiscriminatedTimeoutAtom,
    }

    // -- call group --

    /// `{trace, Pid, call, {M,F,Args}}` or
    /// `{trace, Pid, call, {M,F,Args}, ExtraValue}` when the
    /// match spec uses the `message` action; the extra value
    /// is whatever the match spec produced.
    ///
    /// `mfa` carries the arity-only identity (`mfa.arity` == arg
    /// count). `args` is `Some` when the trace flag captured the
    /// actual argument list; `None` when only arity was recorded
    /// (the common case).
    Call {
        mfa: Mfa,
        /// Captured argument list, when the trace flag produced
        /// args rather than arity. `None` means arity-only mode.
        args: Option<Vec<erly_etf::Term>>,
        extra: Option<erly_etf::Term>,
    },
    /// `{trace, Pid, return_to, {M,F,A}}`. Arity-only. `mfa` is `None`
    /// when the fourth element is the atom `undefined` (return PC could not
    /// be resolved -- BIF returns, fun exits, NIF returns).
    /// See `erl_trace.c:1046` (`erts_trace_return_to`).
    ReturnTo { mfa: Option<Mfa> },
    /// `{trace, Pid, return_from, {M,F,A}, ReturnValue}`.
    /// Arity-only on the MFA.
    ReturnFrom { mfa: Mfa, return_value: erly_etf::Term },
    /// `{trace, Pid, exception_from, {M,F,A}, {Class, Value}}`.
    /// Arity-only on the MFA.
    ExceptionFrom { mfa: Mfa, class: ExceptionClass, value: erly_etf::Term },

    // -- procs group --

    /// `{trace, ParentPid, spawn, ChildPid, {M,F,Args}}`.
    /// `tracee` (in the enclosing `TraceMessage`) is the parent.
    Spawn {
        child: erly_symbols::Pid,
        mfa: Mfa,
        /// Captured argument list when spawn was recorded with the
        /// args form; `None` in arity form.
        args: Option<Vec<erly_etf::Term>>,
    },
    /// `{trace, ChildPid, spawned, ParentPid, {M,F,Args}}`.
    /// `tracee` (in the enclosing `TraceMessage`) is the child.
    Spawned {
        parent: erly_symbols::Pid,
        mfa: Mfa,
        /// Captured argument list when spawned was recorded with
        /// the args form; `None` in arity form.
        args: Option<Vec<erly_etf::Term>>,
    },
    /// `{trace, Pid, exit, Reason}`. Reason can be any term.
    Exit { reason: erly_etf::Term },
    /// `{trace, Pid, link, ToPid}` (procs context).
    Link { to: erly_symbols::Pid },
    /// `{trace, Pid, unlink, ToPid}` (procs context).
    Unlink { to: erly_symbols::Pid },
    /// `{trace, Pid, getting_linked, FromPid}`.
    GettingLinked { from: erly_symbols::Pid },
    /// `{trace, Pid, getting_unlinked, FromPid}`.
    GettingUnlinked { from: erly_symbols::Pid },
    /// `{trace, Pid, register, Name}`.
    Register { name: erly_symbols::Atom },
    /// `{trace, Pid, unregister, Name}`.
    Unregister { name: erly_symbols::Atom },

    // -- ports group --

    /// `{trace, Port, open, Pid, Driver}`.
    PortOpen { connected_pid: erly_symbols::Pid, driver: erly_symbols::Atom },
    /// `{trace, Port, closed, Reason}`.
    PortClosed { reason: erly_etf::Term },
    /// `{trace, Port, link, ToPid}` (port-tracee context -- port linking to a pid).
    PortLink { to: erly_symbols::Pid },
    /// `{trace, Pid, link, ToPort}` (pid-tracee context -- pid linking to a port).
    ///
    /// `link/1` accepts both pids and ports. When a traced pid calls
    /// `link(Port)`, the emulator emits the same `link` tag with a port-shaped
    /// target; the target term shape is the discriminator.
    LinkPort { to: erly_symbols::Port },
    /// `{trace, Port, unlink, ToPid}` (port-tracee context -- port unlinking from a pid).
    PortUnlink { to: erly_symbols::Pid },
    /// `{trace, Pid, unlink, ToPort}` (pid-tracee context -- pid unlinking from a port).
    ///
    /// Symmetric to `LinkPort`: same `unlink` tag, port-shaped target,
    /// pid-shaped tracee.
    UnlinkPort { to: erly_symbols::Port },
    /// `{trace, Port, getting_linked, FromPid}` (port-tracee context -- port notified of link).
    PortGettingLinked { from: erly_symbols::Pid },
    /// `{trace, Pid, getting_linked, FromPort}` (pid-tracee context -- pid notified of link from port).
    ///
    /// When a port initiates a link to a traced pid, the pid receives a
    /// `getting_linked` event with the port as the `from` term.
    GettingLinkedPort { from: erly_symbols::Port },
    /// `{trace, Port, getting_unlinked, FromPid}` (port-tracee context -- port notified of unlink).
    PortGettingUnlinked { from: erly_symbols::Pid },
    /// `{trace, Pid, getting_unlinked, FromPort}` (pid-tracee context -- pid notified of unlink from port).
    ///
    /// Symmetric to `GettingLinkedPort`: same `getting_unlinked` tag,
    /// port-shaped `from`, pid-shaped tracee.
    GettingUnlinkedPort { from: erly_symbols::Port },

    // -- running_procs group --

    /// `{trace, Pid, in, MFA}`.  `MFA` is `{M,F,A}` arity-only,
    /// or `0` on a port boundary (the emulator emits the literal
    /// integer 0 when scheduling state crosses to/from a port).
    ProcIn { mfa: Option<Mfa> },
    /// `{trace, Pid, out, MFA}`.
    ProcOut { mfa: Option<Mfa> },
    /// `{trace, Pid, in_exiting, MFA}`.
    ProcInExiting { mfa: Option<Mfa> },
    /// `{trace, Pid, out_exiting, MFA}`.
    ProcOutExiting { mfa: Option<Mfa> },
    /// `{trace, Pid, out_exited, MFA}`.
    ProcOutExited { mfa: Option<Mfa> },

    // -- running_ports group --

    /// `{trace, Port, in, AtomOrInteger}`. The fourth element is
    /// either a driver-callback atom (e.g. `open`, `command`,
    /// `flush`) for specific driver callback transitions
    /// (`io.c:691,733,1009,1043,3674,3680`), or integer 0 for
    /// normal port scheduling (`erl_trace.c:2300`,
    /// `erl_port_task.c:1112,1715`). No OTP call site passes a
    /// port term here.
    PortIn { what: PortRunningWhat },
    /// `{trace, Port, out, AtomOrInteger}`.
    PortOut { what: PortRunningWhat },
    /// `{trace, Port, in_exiting, AtomOrInteger}`.
    PortInExiting { what: PortRunningWhat },
    /// `{trace, Port, out_exiting, AtomOrInteger}`.
    PortOutExiting { what: PortRunningWhat },
    /// `{trace, Port, out_exited, AtomOrInteger}`.
    PortOutExited { what: PortRunningWhat },

    // -- gc group --

    /// `{trace, Pid, gc_minor_start, GcInfo}`.
    GcMinorStart { info: GcInfo },
    /// `{trace, Pid, gc_minor_end, GcInfo}`.
    GcMinorEnd { info: GcInfo },
    /// `{trace, Pid, gc_major_start, GcInfo}`.
    GcMajorStart { info: GcInfo },
    /// `{trace, Pid, gc_major_end, GcInfo}`.
    GcMajorEnd { info: GcInfo },
    /// `{trace, Pid, gc_max_heap_size, GcInfo}`. Emitted when a process with
    /// `max_heap_size` set exceeds the limit during GC. Not listed in
    /// `erl_tracer.erl:207-232` but documented in `trace.erl:581-586` and
    /// emitted from `erl_gc.c:3767`. Requires both `garbage_collection`
    /// trace flag and the `max_heap_size` process flag.
    GcMaxHeapSize { info: GcInfo },
}

/// `M:F/A` identity triple. Re-exported from `erly-symbols` per ADR 0019.
/// `mfa.arity` is always the parameter count; when the trace flag captures
/// actual argument values they are carried separately in the enclosing
/// variant's `args: Option<Vec<Term>>` field (see `Call`, `Spawn`,
/// `Spawned`). Return, exception, and running-scheduler tags are always
/// arity-only.
pub use erly_symbols::Mfa;

/// A `send` / `send_to_non_existing_process` target. The
/// emulator emits a pid for live sends, a registered name atom
/// for `Pid ! atom_name`, or a `{name, node}` tuple for
/// `{name, node()} ! Msg` -- each surfaces here as a distinct
/// variant.
pub enum SendTarget {
    Pid(erly_symbols::Pid),
    Port(erly_symbols::Port),
    RegisteredName(erly_symbols::Atom),
    /// `{Name, Node}` shape: a registered name on a remote
    /// node. Node is parsed via `erly_symbols::NodeName`.
    RegisteredOnNode { name: erly_symbols::Atom, node: erly_symbols::NodeName },
    /// A process alias (OTP 24+). `erlang:alias/0` returns a
    /// reference; sending to a reference delivers to the alias
    /// target. Spec: `erlang:alias/0 -> Alias :: reference()`
    /// (`erlang.erl:2129`).
    Alias(erly_symbols::Ref),
}

/// What the running-port ran. Either a driver-callback atom for
/// specific driver-callback transitions, or `Idle` for normal
/// port scheduling (integer 0 on the wire). No OTP call site
/// passes a port term as the `where` argument.
pub enum PortRunningWhat {
    /// Driver-callback atom (e.g. `open`, `command`, `flush`).
    Callback(erly_symbols::Atom),
    /// Normal port scheduling; integer 0 on the wire
    /// (`trace_sched_ports`, `erl_trace.c:2300`).
    Idle,
}

/// `{Class, Value}` from `exception_from`. Class is `error`,
/// `exit`, or `throw` per OTP convention; values outside that
/// set surface as `Other`.
pub enum ExceptionClass {
    Error,
    Exit,
    Throw,
    Other(erly_symbols::Atom),
}

/// Heap / stack accounting payload for `gc_*` events. The
/// emulator emits these as a property list; we lift the
/// canonical keys into typed fields and keep anything else in
/// `extra`.
pub struct GcInfo {
    pub heap_size: Option<u64>,
    pub old_heap_size: Option<u64>,
    pub stack_size: Option<u64>,
    pub recent_size: Option<u64>,
    pub mbuf_size: Option<u64>,
    /// Allocated young-heap block capacity in words (`heap_block_size`,
    /// `erl_gc.c:3632`). Distinct from `heap_size` (used portion).
    pub heap_block_size: Option<u64>,
    /// Allocated old-heap block capacity in words (`old_heap_block_size`,
    /// `erl_gc.c:3631`). Together with `heap_block_size` and `mbuf_size`
    /// yields `total_heap_size` per `erl_gc.c:3676`.
    pub old_heap_block_size: Option<u64>,
    /// Binary virtual heap used in words (`bin_vheap_size`).
    pub bin_vheap_size: Option<u64>,
    /// Binary virtual heap limit in words (`bin_vheap_block_size`).
    pub bin_vheap_block_size: Option<u64>,
    /// Old-generation binary virtual heap used in words (`bin_old_vheap_size`).
    pub bin_old_vheap_size: Option<u64>,
    /// Old-generation binary virtual heap limit in words
    /// (`bin_old_vheap_block_size`).
    pub bin_old_vheap_block_size: Option<u64>,
    /// Heap words needed (gc-*-start) or reclaimed (gc-*-end).
    /// Populated from `trace_gc()` `size` param (`erl_trace.c:1463`).
    /// NOT the machine word size in bytes. Present since OTP 22.
    pub wordsize: Option<u32>,
    /// Any property-list entries not lifted into a typed field.
    /// Order is preserved.
    pub extra: Vec<(erly_symbols::Atom, erly_etf::Term)>,
}

/// Sequential trace label. The emulator carries it as an
/// integer; old-style seq_trace tokens used 0 as "no label".
pub struct SeqLabel(pub i64);

/// The body of a sequential trace event.
pub enum SeqTraceInfo {
    /// `{send, Serial, From, To, Msg}`.
    Send { serial: SeqSerial, from: SeqEndpoint, to: SeqEndpoint, message: erly_etf::Term },
    /// `{receive, Serial, From, To, Msg}`.
    Receive { serial: SeqSerial, from: SeqEndpoint, to: SeqEndpoint, message: erly_etf::Term },
    /// `{print, Serial, From, _, Info}`.  The fourth element
    /// is unused per `dbg.erl`; we discard it.
    Print { serial: SeqSerial, from: SeqEndpoint, info: erly_etf::Term },
}

/// `{PreviousSerial, ThisSerial}` -- the seq_trace serial pair.
pub struct SeqSerial {
    pub previous: u64,
    pub current: u64,
}

/// A seq_trace From / To. Pid, port, or registered-name shape.
pub enum SeqEndpoint {
    Pid(erly_symbols::Pid),
    Port(erly_symbols::Port),
    RegisteredName(erly_symbols::Atom),
    /// `{Name, Node}` for cross-node registered-name endpoints.
    RegisteredOnNode { name: erly_symbols::Atom, node: erly_symbols::NodeName },
}
```

### StreamItem (ADR 0020)

```text
/// Yielded by `iter_frames` and `event_stream`.  Generic over `E`
/// so it covers both the framing layer (`StreamItem<Frame<'_>>`)
/// and the event layer (`StreamItem<TraceEvent>`); re-exported by
/// `erly-fprof` for `StreamItem<FprofEvent>`.
pub enum StreamItem<E, Err = TraceError> {
    /// A successfully decoded event.
    Event(E),

    /// A well-framed body that failed to decode into a typed event.
    /// The iterator advances past the bad frame and continues.
    /// **Not** framing loss -- position is known, no bytes are
    /// unaccounted for.
    Error(TraceError),

    /// Framing was lost.  The scanner advanced `bytes_skipped`
    /// bytes to the next candidate frame header.  Treat as a
    /// timing discontinuity; reset per-process accumulated state.
    Corruption {
        bytes_skipped: usize,
        cause: TraceError,
    },
}
```

The `Error` / `Corruption` distinction is load-bearing for callers:
`Error` = well-framed payload that parsed wrong (skip and continue);
`Corruption` = bytes were lost (gap, reset state).

### Re-exports

```text
pub use erly_etf::DecodeError as EtfDecodeError;
pub use erly_etf::{Term, TermDescription};
pub use erly_symbols::{Atom, NodeName, Pid, Port, Ref};
```

`parse_event` takes a `Term`, `TraceError::UnknownTraceShape` carries a
`TermDescription`, and every tracee, send target, registered name and
node reference in the decoded events is one of the `erly-symbols`
identity types. `DecodeError` is aliased `EtfDecodeError` because a
bare `DecodeError` at this root would read as "the trace file failed to
decode", when what failed is the ETF payload inside a frame.

### Error type

```text
pub enum TraceError {
    /// The 5-byte frame header could not be read because fewer
    /// than 5 bytes remained. Distinct from a clean end-of-input
    /// (which simply ends the iterator).
    TruncatedFrameHeader { remaining: usize },

    /// An Op == 0 frame's declared `Size` exceeds the bytes
    /// remaining in the input.
    TruncatedFrameBody { declared_size: u32, remaining: usize },

    /// The frame header's `Op` byte was neither 0 (term) nor
    /// 1 (drop). `dbg.erl`'s `read_term/3` exits with
    /// `{'bad trace tag', Junk}` in this case; we surface it as
    /// a typed error.
    UnknownFrameOp { op: u8 },

    /// ETF decoding of an Op == 0 payload failed. Wraps the
    /// underlying `erly_etf::DecodeError` for diagnostics.
    Etf(erly_etf::DecodeError),

    /// The decoded term did not match any known
    /// trace-message tuple shape. Carries a shallow term
    /// description without retaining a potentially large
    /// decoded tree. Typical causes: a future OTP version
    /// added a tag we do not yet enumerate, or the file came
    /// from a non-standard tracer NIF.
    UnknownTraceShape { term: TermDescription },

    /// The decoded term matched a known tag at the outer
    /// shape, but a per-tag inner field had the wrong shape
    /// (e.g. a `gc_minor_start` payload that was not a
    /// property list, a `call` MFA tuple that was not 3-arity,
    /// or a `trace_ts` tuple missing its payload or timestamp).
    InvalidTagPayload { tag: &'static str, detail: &'static str },

    /// A `{trace, ...}` or `{trace_ts, ...}` tuple carried a
    /// tag atom not in the known set for this OTP version.
    /// Distinct from `UnknownTraceShape`: the outer tuple
    /// matched the `trace`/`trace_ts` prefix; only the inner
    /// tag atom is unrecognised.
    UnknownTraceTag {
        tag: String,
    },

    /// The tracee element of a `{trace, ...}` tuple was
    /// neither a pid nor a port.
    InvalidTracee,

    /// An integer term could not be represented in the target
    /// numeric type. Fires for `BigInt` values that exceed
    /// `i64`, in-range `i64` values that exceed the target
    /// type (e.g. negative `i32` decoded as `u32` for a
    /// timestamp component), or in-range small integers that
    /// fall outside the target type's valid range. Carries the
    /// field context and a `TermDescription` for diagnostics.
    IntegerOverflow { context: &'static str, term: TermDescription },
}
```

`TraceError` implements `std::error::Error` and `Display`.
`From<erly_etf::DecodeError>` is provided for ergonomic
use inside the parser. Identity types (`Pid`, `Port`) arrive
already-validated from the ETF layer, so no `ConstructionError`
conversion is needed at this layer.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term`, `TermDescription` (from `erly-etf`) -- the term type its
  signatures speak and the decode-diagnostic shape its error variants
  carry.
- `Atom`, `NodeName`, `Pid`, `Port`, `Ref` (from `erly-symbols`) -- the
  identity types this crate's public signatures take and return.

## Out of scope

### Out of domain

- **Writing trace files.** This is a read-only crate. The
  emulator (via the `dbg`-installed trace port driver) writes
  trace files; we read them. Synthetic trace generation for
  testing lives in the test fixtures, not the crate's public
  surface.
- **Live trace subscription.** The crate parses bytes; it does
  not call `erlang:trace/3` on a live node, install tracer
  NIFs, or own a TCP socket. Active subscription (recipe
  encoding, `dbg:tracer` / `dbg:tp` / `dbg:p` setup) is
  `erly-trace-blocking` / `erly-trace-tokio`'s domain;
  passive reads from a `dbg:trace_port(ip, ...)` TCP source
  are `erly-tracer-client`'s domain.
- **Trace rendering.** No `Display` for `TraceEvent` that emits
  the `dbg`-style human-readable line. Callers wanting that
  format render their own; the typed value is the substrate
  for rendering, not a substitute for it. Helper `Display` impls
  are provided on constituent types (`TraceEventKind` tag-name,
  `Timestamp` formatted, `Tracee`, `Mfa` with proper atom quoting,
  `ExceptionClass`, `SendTarget`) so callers can compose their
  own line renderers without re-implementing atom quoting.
- **File / stream I/O.** Sans-io per ADR 0002. The crate
  consumes `&[u8]`; callers own the I/O policy. Streaming
  from a `Read` source (multi-GB file via `BufReader<File>`,
  live TCP via `TcpStream`) is `erly-tracer-client`'s domain.
- **Tracer-NIF authoring.** Writing custom Erlang tracers (the
  `erl_tracer` callback module shape) is an Erlang concern;
  this crate reads what tracers emit, it does not host them.
- **Profile aggregation.** Building a flame graph or call
  histogram from `call` / `return_from` events is a caller
  concern. The typed event stream is the substrate; the
  aggregation algorithm is not.
- **Match-spec compilation.** The `match_spec` action
  vocabulary (`return_trace`, `exception_trace`, `message`,
  `process_dump`) is a tracer-side feature; we surface its
  *effects* on the event stream (via `Call.extra` etc.) but do
  not compile match specs.
- **`call_count` / `call_time` / `call_memory` summaries.** The
  `erlang:trace_pattern(_, true, [call_count])` family does not
  emit per-call events; the data lives on the live VM and is
  read out via `erlang:trace_info/2`. A trace *file* never
  carries it. The wire shape is different from the trace-port
  frame format this crate reads; if a future caller wants to
  ingest those counters, a separate crate owns the new shape.
- **Parallel iteration / chunked decode.** The frame format is
  inherently sequential (no synchronisation marker), so
  parallelism would need a per-byte resync strategy that the
  format does not support. Stays single-threaded.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Older trace-file dialects (pre-OTP-22).** Trace tag set is
  effectively stable from OTP 22 forward; older OTP versions
  emit subtly different tag spellings (e.g. `gc_start` vs
  `gc_minor_start`/`gc_major_start`). v0.1 targets OTP 26+;
  back-compat surfaces as `UnknownTraceShape`. *Engineering
  reason:* fixture corpus for older OTP releases is not yet
  built; decoding the older dialects without committed
  fixtures risks shipping parsers tuned to a single observed
  shape.
- **Cross-OTP-version differential.** The oracle runs against
  the `mise.toml`-pinned OTP. Cross-version validation is
  deferred per the `erly-beam-diff` precedent (multi-toolchain
  build pipeline question). *Engineering reason:* multi-OTP
  test infrastructure is not yet in the workspace.
- **Fuzz target.** A cargo-fuzz target on `frames` and
  `parse_event` lands when a proptest failure surfaces a shape
  proptest cannot generate. *Engineering reason:* fuzzing
  infrastructure is not yet wired into the workspace; the
  proptest covering "never panics on any byte sequence" is the
  v0.1 substitute.

## Definition of done for v0.1

- `Frame`, `TraceEvent`, `TraceMessage`, `SeqTraceMessage`,
  `Tracee`, `Timestamp`, `TimestampUnit`, `TraceEventKind`,
  `Mfa`, `ReceiveMessage`, `SendTarget`, `PortRunningWhat`,
  `ExceptionClass`, `GcInfo`, `SeqLabel`, `SeqSerial`,
  `SeqTraceInfo`, `SeqEndpoint` implemented.
- `frames`, `parse_event`, and `events` implemented; total over
  input shape; never panic on user input; return `Result` for
  recoverable errors.
- `TraceError` with all nine variants reachable via unit tests.
- `TraceEventKind` covers all emitter-side trace tags: the 27 tag
  atoms enumerated in `erl_tracer:trace_tag()` (lines 207-232 of
  `erl_tracer.erl`) plus `gc_max_heap_size` (documented in
  `trace.erl:581-586`, absent from the type spec) -- 28 distinct
  tag atoms across eight groups (send, receive, call, procs, ports,
  running_procs, running_ports, gc), expanding to 41 enum variants
  because the crate discriminates pid-tracee and port-tracee contexts
  for link, unlink, getting_linked, getting_unlinked, and the five
  running_* tags (in, out, in_exiting, out_exiting, out_exited appear
  in both running_procs and running_ports). Each group's payload shape
  matches the corresponding `trace_*` function in `erl_trace.c`.
- Real-fixture corpus: at minimum four committed binary trace
  files under `crates/erly-trace-events/tests/fixtures/`:
  - `basic-procs.trc` -- spawn / spawned / exit / link /
    register from a synthetic three-process toy. Exercises
    the procs-group payload shapes and the parent/child
    `tracee` distinction.
  - `call-return.trc` -- call / return_from / return_to /
    exception_from from a function that calls into another
    module and then raises. Exercises the call-group MFA
    args/arity distinction and the `extra` field on `call`.
  - `gc-events.trc` -- gc_minor_start / gc_minor_end /
    gc_major_start / gc_major_end from a process that
    allocates enough to trigger a major GC. Exercises the
    `GcInfo` property-list lifting.
  - `send-recv.trc` -- send / receive between two processes,
    with one half captured under the `timestamp` flag and the
    other half without. Exercises the `Timestamp` /
    `Option<Timestamp>` distinction.
  Fixtures regenerate via `cargo xtask gen-trace-events-fixtures`
  which spins up an ephemeral OTP node, runs a known trace
  scenario through `dbg:tracer(port, dbg:trace_port(file, _))`,
  and copies the result. Generation is hermetic: the node
  spawns with `-noshell -no_epmd`, runs a known sequence, and
  exits.
- Differential oracle per ADR 0008: a probe escript drives
  `dbg:trace_client(file, fun handler/2)` against each fixture
  and emits a per-event TOML digest covering the tag, tracee,
  timestamp shape, and per-tag payload fields. Our parser's
  output (frame count, drop count, per-event digest) is
  asserted to match the oracle's digest. Probe lives at
  `crates/xtask/oracles/trace-events/probe.erl`; digest at
  `crates/erly-trace-events/tests/fixtures/trace_events_oracle.toml`.
- Frame-iterator property tests: every byte of valid input is
  consumed (sum of frame sizes plus per-frame 5-byte headers
  equals input length); a truncated tail surfaces as
  `TruncatedFrameHeader` or `TruncatedFrameBody`; an invalid
  `Op` byte surfaces as `UnknownFrameOp`.
- Streaming-resync iterator tests (ADR 0020) covering
  `iter_frames` / `event_stream`: a clean input yields no
  `StreamItem::Corruption`; a corrupted middle byte yields
  `Corruption { bytes_skipped > 0, .. }` and resumes on the
  next valid frame; a truncated tail yields a final
  `StreamItem::Error`; and an input with no valid resync
  candidate yields a terminal error rather than spinning. Live
  at `crates/erly-trace-events/tests/streaming_resync.rs`.
- Per-tag unit tests covering each tag's "wrong shape" failure
  path (e.g. `call` with a 4-arity MFA tuple, `gc_minor_start`
  with a non-list payload).
- "Never panics on any byte sequence" proptest on `frames`
  followed by `parse_event` of each yielded `Term`.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green
  (`cargo build --workspace`,
  `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check --all`,
  `cargo xtask check-layers`).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied trace bytes from the user's own
emulator. Same-access caveat applies: a user analysing a trace
they themselves captured. The parser fails clean on malformed
input (returns `Err`, never panics) but does not defend against
adversarial input designed to exhaust resources -- per the trust
model, that is out of scope. Per format-crate convention the
ETF layer's declared-size and count limits are the relevant
correctness bounds; this crate inherits them via `erly-etf` and
adds none of its own. ETF nesting is decoded iteratively without
a fixed depth ceiling.

A drop frame is *not* an error condition; it is a fact of
real-world traces (the trace-port queue overflowed) and is
exposed via `TraceEvent::Drop(N)` with the count.

## Performance budget

- Workload: per-trace-file streaming. Sizes range from a few
  hundred KB (a one-shot test capture) to multi-GB (a live-load
  capture of a busy production node). The parser is single-pass
  over the bytes; allocation is one `Term` per Op == 0 frame
  via the `erly-etf` decoder, plus one typed `TraceEvent` per
  frame.
- Budget: linear in file size. Bounded by `erly-etf`'s decode
  throughput; the typed-projection pass over a decoded `Term`
  is O(arity-of-tuple) and dwarfed by the ETF decode itself.
  Projection consumes the decoded tree: message bodies, MFA
  argument lists, sequential-trace payloads, exception values,
  and GC proplist values move into the typed event rather than
  being recursively cloned.
  Target: under 1.5 seconds per GB of trace-file input on a
  modern machine for `events()` end-to-end.
- Benchmarks: deferred (ADR 0015). The multi-GB workload is
  realistic but generating a reproducible 100MB synthetic
  fixture deterministically across OTP versions requires a
  fixture-generation strategy not yet in place. Two benches
  are planned once that blocker resolves: an end-to-end bench
  over `events` (frames + ETF decode + typed projection)
  asserting a 100MB trace decodes in under 150ms on the CI
  host, and a microbench over `parse_event` alone against
  pre-decoded `Term` fixtures to attribute regressions to the
  typed-projection layer vs the ETF layer.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs (truncated header, unknown op, invalid
  tracee, malformed gc payload, malformed call MFA). Per-tag
  happy-path tests with hand-built `erly_etf::Term` values
  covering every variant of `TraceEventKind`. Per-timestamp
  tests covering all three `Timestamp` variants (now-style,
  monotonic, strict-monotonic) on a representative tag.
- **Real fixtures.** Four committed binary trace files (see
  Definition of done). Tests assert per-fixture: frame count,
  drop count, per-event tag distribution, presence of
  `Timestamp` where the trace was captured with `timestamp`.
  The fixture generator runs the OTP node with `-sname`; this
  produces fixtures representative of typical production
  recordings, not a workaround for `creation=0` failures
  (ADR 0012 relaxed `erly-symbols::Pid::new` to accept
  `creation=0`, so traces from non-distributed nodes decode
  cleanly too).
- **Differential oracle.** Per ADR 0008. Probe drives
  `dbg:trace_client(file, _)` and emits a per-event TOML
  digest; our parser's frame totals, drop totals, timestamp
  presence, and exact distinct event-tag set match. Regenerate via
  `cargo xtask gen-trace-events-oracle` against
  `mise.toml`-pinned OTP. The oracle is the load-bearing
  correctness check for tag-shape parsing -- property tests
  against our own model cannot catch implementation bias
  (ADR 0008).
- **Property tests.** Frame-iterator invariants
  (consumed-bytes-equal-input-bytes, no overlapping frames).
  `frames` total: never panics on any byte sequence
  (proptest-generated; clipped to a max length to keep test
  time bounded). `parse_event` total on any
  `erly_etf::Term` (proptest-generated terms): returns either
  `Ok(TraceEvent)` or `Err(TraceError)`, never panics.
- **ADR 0018 probe tests** (`tests/probe.rs`, 16 tests):
  positive cases for each of the four committed fixture types
  (basic-procs, call-return, gc-events, send-recv); negative
  cases for 12 foreign formats (halt-log, wrap-log, fprof
  trace, cprof ETF, DETS, ETS snapshot, Gleam cache, BEAM IFF,
  ETF nil, crash dump, empty bytes, all-zeros); mutual-exclusion
  property relative to `erly-fprof::probe` and
  `erly-disk-log::probe` verified inline.
- **No fuzz target at v0.1.** The proptest covering "never
  panics on any byte sequence" is the close-substitute. A
  cargo-fuzz target lands when a proptest failure surfaces a
  shape proptest cannot generate.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. The `frames`
iterator borrows from the input slice (zero-copy framing); ETF
decoding owns its own term tree per the existing `erly-etf`
contract. Std-only plus `erly-symbols` and `erly-etf`. No
salsa. No `unsafe`, no panics on user input. The crate ships
with no logging; errors are values surfaced through
`TraceError`.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and enables the matching feature on `erly-etf`
and `erly-symbols` so embedded `Term` and identity-type values
derive correctly. `Term` direct-derives (structural; the only
invariant is the type's shape). Embedded identity types (`Atom`,
`Pid`, `Port`, etc.) validate via their respective crates'
`serde` features. `TraceError` is intentionally **not**
serde-derived -- errors are returned at the call site, not
persisted.

All public event types derive `Hash` (`TraceEvent`, `TraceMessage`,
`SeqTraceMessage`, `Tracee`, `Timestamp`, `TraceEventKind`,
`ReceiveMessage`, `Mfa`, `SendTarget`, `PortRunningWhat`,
`ExceptionClass`, `GcInfo`, `SeqLabel`, `SeqTraceInfo`, `SeqSerial`,
`SeqEndpoint`). This cascades cleanly: every embedded type already
has `Hash` -- `Term` via `EtfFloat`'s `to_bits()`-based manual impl,
identity types (`Atom`, `Pid`, `Port`, `Ref`, `NodeName`) via their
own derives or manual impls. `TimestampUnit` also derives `Hash`
(it is a unit enum rather than an event type, but callers storing
it alongside event data get the trait for free). `TraceError` does
not derive `Hash` (errors are transient, not stored).

`Timestamp` additionally derives `PartialOrd` and `Ord`. Since the
three variants are not cross-comparable (different units, different
epochs), the `Ord` impl is primarily useful for same-variant
ordering inside sorted collections; mixing variants in a sorted set
is a caller bug. The variant order is by declaration
(NowStyle < Monotonic < StrictMonotonic).

`Timestamp::delta_to(&self, later: &Timestamp) -> Option<i64>`:
returns the signed delta in the same units as the source variant
(microseconds for `NowStyle`, native time units for `Monotonic` and
`StrictMonotonic`). Returns `None` when `self` and `later` are
different variants. Negative results are valid when `later` is before
`self`. `NowStyle` deltas compute the intermediate in `i128` so no
accepted `u32` component overflows (a single absolute value can reach
`~4.29e21` us at `u32::MAX` mega-seconds, beyond `i64`); the `i64`
result is saturating, clamping to `i64::MIN`/`i64::MAX` for the
degenerate case of timestamps more than `~292_471` years apart.
`Monotonic` and `StrictMonotonic` subtraction follows the same
saturating contract across the full `i64` input range. The `Display`
impl likewise renders in `u128`. See `TimestampUnit` for the conversion
helpers that turn a delta into a portable unit.

`TimestampUnit` enum (`Microsecond`, `Nanosecond`, `NativeMonotonic`):
names the unit associated with a `delta_to` result. Tools attach it
once at file level (from a config flag or recording-time annotation)
rather than storing it per event (wasteful for million-event streams
where all events share the same unit). Conversion helpers:
- `delta_to_microseconds(delta: i64) -> Option<i64>`: returns `None`
  for `NativeMonotonic` (platform-specific; tool must resolve from
  `erlang:system_info(time_unit)` or recording annotation).
- `delta_to_nanoseconds(delta: i64) -> Option<i64>`: same caveat for
  `NativeMonotonic`; microsecond-to-nanosecond conversion saturates at
  the `i64` bounds. Derives `Hash, PartialOrd, Ord`; `serde` feature
  adds `Serialize, Deserialize`.

Programmatic constructors for test harnesses and simulators (no
validation; for parsed data use `parse_event` / `events`):
- `TraceEvent::trace(message: TraceMessage) -> Self`
- `TraceEvent::seq_trace(message: SeqTraceMessage) -> Self`
- `TraceMessage::new(tracee: Tracee, event: TraceEventKind, timestamp: Option<Timestamp>) -> Self`
- `SeqTraceMessage::new(label: SeqLabel, info: SeqTraceInfo, timestamp: Option<Timestamp>) -> Self`

## Open questions

1. **`SendTarget::RegisteredName` vs `SendTarget::Pid`
   ambiguity for self-sends.** The emulator emits `send` with
   the resolved pid as the `To` element when the source code
   was `Pid ! Msg`, and the registered name atom when the
   source code was `name ! Msg`. v0.1 surfaces these as
   distinct variants based on the on-the-wire term shape. We
   do *not* resolve registered names back to pids -- that
   requires live runtime state we do not have. This is the
   right shape; it is called out here so callers know the
   crate does not fabricate the pid for a registered-name
   send.
2. **`call` extra-value shape.** The `message` match-spec
   action lets a tracer attach an arbitrary value to a `call`
   event. v0.1 surfaces it as a raw `erly_etf::Term` in
   `Call.extra`. Some match specs encode structured payloads
   here; v0.1 does not interpret them. Callers needing
   structured interpretation parse the term themselves. This
   is a deliberate cut, not a deferral -- the structured
   shape is caller-defined and not part of the trace
   format.
3. **`process_dump` action.** A match spec with
   `{return_trace}` plus a `process_dump` element emits a
   `call` event whose `extra` contains the entire process
   dump as a binary. v0.1 surfaces it as a `Binary` term
   inside `Call.extra` without further decoding. Decoding
   the process-dump format is `erly-crashdump`'s domain (the
   format is similar but not identical); cross-crate use is
   the caller's choice.
4. **Timestamp comparability across `Timestamp` variants.** The
   three timestamp variants are not directly comparable to one
   another (different units, different epochs). v0.1 carries
   them as the emulator emitted them; comparison is a
   caller concern. We do not attempt a unified `Instant`-style
   abstraction because the unit conversion requires
   `erlang:system_info(time_unit)` from the originating VM,
   which is not in the trace file.
5. **Op==0 frame whose ETF body decodes to a non-tuple.** The
   binary file format permits any ETF term in the body
   (`binary_to_term/1` is unconstrained). Real traces are
   always tuples, but a hostile or buggy producer could write
   a non-tuple. v0.1 surfaces these as
   `TraceError::UnknownTraceShape`, which is the conservative
   behaviour -- the alternative (a `TraceEvent::Other(Term)`
   variant) would push the discrimination cost onto every
   caller.
6. **`{drop, N}` in-band term vs Op==1 framing.** The format
   admits two shapes for drop notifications: an Op == 1 frame
   header (no body), and an Op == 0 frame whose body is the
   ETF term `{drop, N}`. Both appear in real captures. v0.1
   normalises both shapes into `TraceEvent::Drop(N)` so
   callers do not need to discriminate. The `Frame` API
   exposes only the Op == 1 case (because `Frame::Term`'s body
   is an undecoded ETF blob); callers using `frames()`
   directly will see the in-band `{drop, N}` as a Term frame
   and need to decode it themselves if they want it
   normalised. `events()` does the normalisation.
7. **Typed discriminator for the `Receive` timeout-branch
   case.** RESOLVED. `TraceEventKind::Receive` now carries a
   typed `ReceiveMessage` enum with three variants:
   `Consumed(Term)`, `TimeoutBranch`, and
   `UndiscriminatedTimeoutAtom`. The discriminator is the
   5th-element PAM result (Node, the first match-spec head
   element) from `[{['$1', '_', '_'], [], [{message, '$1'}]}]`
   installed by `erly-trace-blocking` when the `'receive'` flag is
   enabled. `TimeoutBranch` requires BOTH: Node ==
   `atom("clock_service")` AND Msg == `atom("timeout")`. Using
   both conditions rules out the `clock_service`-originated
   time-offset monitor messages (which carry a structured
   5-tuple, not the bare timeout atom). The
   `UndiscriminatedTimeoutAtom` variant handles the residual
   4-element `{trace, Pid, 'receive', timeout}` shape from
   captures without the match-spec setup.

## Notes on design choices

Three load-bearing decisions:

- **Two-layer API (`frames` + `parse_event`, with `events` as
  the convenience).** Some callers want raw frame access
  (drop counts, byte offsets, unknown-tag diagnostics); others
  want the typed event stream. The split lets us serve both
  without a second crate. The convenience `events()`
  composition is the path most callers take.
- **`Tracee` distinguishes pid from port at the type level.**
  The OTP `tracee()` type is `port() | pid() | undefined`,
  with `undefined` reserved for tracer-NIF callbacks (not
  trace-file events). v0.1 keeps the distinction because the
  per-tag analysis often cares which it is (a `gc_minor_start`
  on a port is a bug; a `closed` on a pid is a bug). Erasing
  the distinction would push that discrimination cost onto
  every caller.
- **Per-tag enum variants, not a `tag: Atom` field.** The
  alternative shape -- `TraceEventKind { tag: Atom, payload:
  Term }` -- is smaller code but pushes the per-tag tuple
  matching onto every caller. The whole point of this crate
  is to do that matching once. The 30-variant enum is the
  cost of the decision; in exchange, callers get exhaustive
  match-checking from the compiler when they handle trace
  events.
